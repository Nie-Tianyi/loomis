//! Agent runtime — UI-facing façade over the assembled agent.
//!
//! The [`Runtime`] owns the agent, its shared state, and the background
//! driver task. Frontends send [`RuntimeCommand`]s, consume the
//! [`AgentEvent`](crate::AgentEvent) stream, and call the sync façade
//! methods for quick queries. Session operations complete via [`SessionNotice`].
//!
//! ## Channel topology
//!
//! ```text
//! UI thread                            Driver task (tokio::spawn)
//! ─────────                            ────────────────────────
//! Runtime::send ── RuntimeCommand ──→  cmd_rx
//! agent_rx ←────── AgentEvent ──────── agent_tx (agent loop + SandboxHook + user cmds)
//! ```
//!
//! The driver drains in-flight work before handing off session ownership.
//! Synchronous approvals and shell commands use the blocking pool.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};

use agent_oxide::deepseek::DeepSeekClient;
use agent_oxide::engine::{Agent, AgentEvent, ResponseRouter};
use agent_oxide::memory::{Memory, PendingHints, SharedMemory};
use agent_oxide::observability::TraceStore;

use agent_oxide::provider::Role;
use agent_oxide::sandbox::shell_filter::{CommandVerdict, ShellFilter};
use agent_oxide::skills::{ActiveSkills, SkillRegistry};
use futures_util::FutureExt;
use tokio::sync::mpsc;

use crate::InterventionResponse;
use crate::app::{self, AgentKit};
use crate::config::CoreConfig;
use crate::hooks::PlanModeState;
use crate::tools::{TodoItem, archive_plan};
use crate::user_shell::execute_shell_command;

mod sessions;
pub use sessions::SessionNotice;
pub(crate) use sessions::Sessions;

// ── Commands ───────────────────────────────────────────────────────────────

/// Commands sent from the UI thread to the agent driver task.
#[derive(Debug, Clone)]
pub enum RuntimeCommand {
    /// User submitted a message — push to memory and run the agent loop.
    RunAgent(String),
    /// User typed !command — execute shell command asynchronously.
    RunShell(String),
    /// Queue a skill activation at a complete tool boundary.
    LoadSkill(String),
    /// Cancel the currently-running generation.
    CancelGeneration,
    /// Retire active context while keeping the session ID and recorded history.
    ClearContext,
    /// Start a new session, preserving the workspace seed.
    ClearConversation,
    /// User responded to an intervention prompt.
    InterventionResponse {
        request_id: String,
        response: InterventionResponse,
    },
    /// Confirm pending JSONL writes and optionally change the display title.
    SaveSession(Option<String>),
    /// Request a list of sessions without blocking the frontend.
    ListSessions,
    /// Switch to a saved session by canonical UUID.
    OpenSession(String),
    /// Signal the driver task to exit.
    Shutdown,
}

// ── Runtime ─────────────────────────────────────────────────────────────────

/// Shared handle to a fully-assembled agent runtime. Cheap to clone
/// (`Arc` inside) — a frontend can hold one in its event loop and hand
/// clones to handlers (e.g. a web server's request handlers).
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<RuntimeInner>,
}

/// Internal state shared between the runtime handle and the driver task.
struct RuntimeInner {
    /// Transferred to the driver once on spawn.
    agent: Mutex<Option<Agent<DeepSeekClient>>>,
    /// Active only when the integration path was explicitly selected.
    sessions: Sessions,
    /// Awaited after terminal cleanup to surface final synchronization errors.
    driver: Mutex<Option<tokio::task::JoinHandle<Result<(), String>>>>,
    memory: SharedMemory,
    tool_names: Vec<String>,
    /// Names of the registered subagent tools (definition names).
    subagent_names: Vec<String>,
    model: String,
    /// Sending half of the agent-event channel — the agent loop, sandbox
    /// hook, and driver all emit through it.
    agent_tx: mpsc::UnboundedSender<AgentEvent>,
    /// Sending half of the command channel — frontends send through it.
    cmd_tx: mpsc::UnboundedSender<RuntimeCommand>,
    /// Receiving halves handed to the driver on [`Runtime::spawn`].
    /// Wrapped in `Option` so the event stream has exactly one consumer.
    rx_pair: Mutex<
        Option<(
            mpsc::UnboundedReceiver<RuntimeCommand>,
            mpsc::UnboundedReceiver<AgentEvent>,
        )>,
    >,
    /// Routes intervention responses to the correct requester
    /// (SandboxHook, AskUserQuestionTool, …).
    response_router: Arc<ResponseRouter>,
    /// Queue for user hints injected during active agent runs.
    /// Drained by the agent loop before each LLM call.
    pending_hints: PendingHints,
    /// Shared todo list state — written by [`TodoTool`](crate::tools::TodoTool),
    /// read by frontends.
    todos: Arc<RwLock<Vec<TodoItem>>>,
    /// Shared trace store — written by ObservabilityHook, read by frontends.
    trace_store: Arc<TraceStore>,
    /// Shared plan-mode toggle between frontend and PlanModeHook.
    plan_mode: Arc<PlanModeState>,
    /// Directory where approved plans are archived (`.loomis/plan/`).
    plan_dir: PathBuf,
    /// Discovered skills — read-only after startup.
    skill_registry: Arc<SkillRegistry>,
    /// Currently active skills — written by SkillTool, read by SkillHook.
    active_skills: ActiveSkills,
    /// Shell-command policy — the same instance backing SandboxHook,
    /// reused to classify user `!command` invocations.
    shell_filter: ShellFilter,
    /// Shell execution chain — runs user `!command` invocations after
    /// [`shell_filter`](Self::shell_filter) classification.
    shell_runner: agent_oxide::sandbox::ShellRunner,
    /// Workspace root — all file operations are relative to it.
    workspace_root: PathBuf,
}

/// Cheap per-frame read handles for a frontend. All fields are `Arc`
/// clones — acquiring them never allocates or blocks.
pub struct UiState {
    pub model: String,
    pub memory: SharedMemory,
    pub tool_names: Vec<String>,
    /// Names of the registered subagent tools (definition names) — used
    /// to render subagent tool summaries.
    pub subagent_names: Vec<String>,
    pub todos: Arc<RwLock<Vec<TodoItem>>>,
    pub pending_hints: PendingHints,
    pub trace_store: Arc<TraceStore>,
    pub plan_mode: Arc<PlanModeState>,
    pub plan_dir: PathBuf,
    pub skill_registry: Arc<SkillRegistry>,
    pub active_skills: ActiveSkills,
    pub shell_filter: ShellFilter,
}

/// Outcome of approving the plan.
pub enum ApproveOutcome {
    /// Plan mode was not active — nothing to approve.
    NotInPlanMode,
    /// Plan mode deactivated. `archive` is the archived path, the archiving
    /// error, or `Ok(None)` when the plan file was empty.
    Approved {
        archive: Result<Option<PathBuf>, String>,
    },
}

/// Failure while assembling the runtime.
#[derive(Debug)]
pub enum BuildError {
    /// The framework rejected the assembled context.
    Engine(agent_oxide::AgentError),
    /// Workspace filesystem creation failed (root missing or unusable).
    Workspace(agent_oxide::sandbox::FsError),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::Engine(error) => write!(f, "Cannot build engine: {error}"),
            BuildError::Workspace(e) => write!(f, "Cannot create workspace: {e}"),
        }
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Engine(error) => Some(error),
            Self::Workspace(error) => Some(error),
        }
    }
}

impl Runtime {
    /// Assemble the agent (tools, hooks, sandbox, channels).
    /// JSONL setup awaits exclusive creation and synchronization.
    pub async fn build(config: CoreConfig) -> Result<Self, BuildError> {
        let sessions = Sessions::new(config.workspace_root.join(&config.sessions_dir));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<RuntimeCommand>();
        let kit: AgentKit = app::assemble(
            &config.api_key,
            &config.workspace_root,
            &config.model,
            &config.flash_model,
            &config.resolve_sandbox(),
            &sessions,
        )
        .await?;
        let AgentKit {
            agent,
            memory,
            tool_names,
            model,
            agent_rx,
            agent_tx,
            response_router,
            pending_hints,
            todos,
            trace_store,
            plan_mode,
            plan_dir,
            skill_registry,
            active_skills,
            subagent_names,
            shell_filter,
            shell_runner,
        } = kit;

        Ok(Self {
            inner: Arc::new(RuntimeInner {
                agent: Mutex::new(Some(agent)),
                sessions,
                driver: Mutex::new(None),
                memory,
                tool_names,
                subagent_names,
                model,
                agent_tx,
                cmd_tx,
                rx_pair: Mutex::new(Some((cmd_rx, agent_rx))),
                response_router,
                pending_hints,
                todos,
                trace_store,
                plan_mode,
                plan_dir,
                skill_registry,
                active_skills,
                shell_filter,
                shell_runner,
                workspace_root: config.workspace_root,
            }),
        })
    }

    /// Start the driver task and return the agent-event stream.
    ///
    /// Must be called from inside a tokio runtime. The stream has a single
    /// consumer — calling `spawn` twice panics.
    pub fn spawn(&self) -> mpsc::UnboundedReceiver<AgentEvent> {
        let mut slot = self
            .inner
            .rx_pair
            .lock()
            .expect("runtime receiver lock poisoned");
        let (cmd_rx, agent_rx) = slot.take().expect(
            "Runtime::spawn called more than once — the event stream has a single consumer",
        );
        let inner = Arc::clone(&self.inner);
        let agent = inner
            .agent
            .lock()
            .expect("agent lock poisoned")
            .take()
            .expect("agent already taken");
        let task =
            tokio::spawn(
                async move { sessions::drive(&inner, &inner.sessions, agent, cmd_rx).await },
            );
        *self.inner.driver.lock().expect("driver lock poisoned") = Some(task);
        agent_rx
    }

    /// Poll for the next session response without blocking the UI thread.
    pub fn session_notice(&self) -> Option<SessionNotice> {
        self.inner.sessions.receive()
    }

    /// Stop the driver, drain the writer and return any close or task error.
    pub async fn shutdown_and_wait(&self) -> Result<(), String> {
        let task = self
            .inner
            .driver
            .lock()
            .map_err(|_| "driver lock poisoned")?
            .take();
        if let Some(task) = task {
            let _ = self.inner.cmd_tx.send(RuntimeCommand::Shutdown);
            task.await.map_err(|error| error.to_string())??;
        }
        Ok(())
    }

    /// Cheap per-frame read handles.
    pub fn ui(&self) -> UiState {
        UiState {
            model: self.inner.model.clone(),
            memory: self.inner.memory.clone(),
            tool_names: self.inner.tool_names.clone(),
            subagent_names: self.inner.subagent_names.clone(),
            todos: self.inner.todos.clone(),
            pending_hints: self.inner.pending_hints.clone(),
            trace_store: self.inner.trace_store.clone(),
            plan_mode: self.inner.plan_mode.clone(),
            plan_dir: self.inner.plan_dir.clone(),
            skill_registry: self.inner.skill_registry.clone(),
            active_skills: self.inner.active_skills.clone(),
            shell_filter: self.inner.shell_filter.clone(),
        }
    }

    // ── Commands ────────────────────────────────────────────────

    /// Send a command to the driver task (infallible — unbounded channel).
    pub fn send(&self, cmd: RuntimeCommand) {
        if self.inner.cmd_tx.send(cmd).is_err() {
            tracing::error!("Failed to send RuntimeCommand to driver");
        }
    }

    /// Submit a user message and run the agent loop.
    pub fn run_agent(&self, input: String) {
        self.send(RuntimeCommand::RunAgent(input));
    }

    /// Cancel the currently-running generation.
    pub fn cancel_generation(&self) {
        self.send(RuntimeCommand::CancelGeneration);
    }

    /// Reset the conversation, preserving system prompts.
    pub fn clear_conversation(&self) {
        self.send(RuntimeCommand::ClearConversation);
    }

    /// Execute a user `!command` and share the output with the agent.
    pub fn run_shell(&self, command: String) {
        self.send(RuntimeCommand::RunShell(command));
    }

    /// Route an intervention answer (sandbox approval, ask_user_question,
    /// plan approval) to the waiting requester.
    pub fn respond_intervention(&self, request_id: String, response: InterventionResponse) {
        self.send(RuntimeCommand::InterventionResponse {
            request_id,
            response,
        });
    }

    /// Signal the driver to stop and persist the conversation.
    pub fn shutdown(&self) {
        self.send(RuntimeCommand::Shutdown);
    }

    // ── Sync façade — called directly from the UI thread ─────────

    /// Queue a hint for the next LLM call. Used while the agent is running —
    /// hints must not be pushed straight into memory mid-tool-call (that
    /// would violate the provider API contract).
    pub fn inject_hint(&self, text: String) {
        let queued = self
            .inner
            .memory
            .read()
            .and_then(|snapshot| self.inner.pending_hints.push(snapshot.context_id(), text));
        if let Err(error) = queued {
            self.inner
                .sessions
                .notify(SessionNotice::Error(error.to_string()));
        }
    }

    /// Toggle plan mode — the shared atomic backing PlanModeHook.
    pub fn set_plan_mode(&self, active: bool) {
        self.inner.plan_mode.active.store(active, Ordering::SeqCst);
    }

    pub fn plan_mode_active(&self) -> bool {
        self.inner.plan_mode.active.load(Ordering::SeqCst)
    }

    /// Approve the plan (if plan mode is active): archive `.loomis/plan.md`
    /// and deactivate plan mode.
    pub fn approve_plan(&self) -> ApproveOutcome {
        if !self.plan_mode_active() {
            return ApproveOutcome::NotInPlanMode;
        }
        // Archive the plan before deactivating.
        let plan_path = self.inner.workspace_root.join(".loomis").join("plan.md");
        let plan_dir = self.inner.plan_dir.clone();
        let archive = match std::fs::read_to_string(&plan_path) {
            Ok(content) if !content.trim().is_empty() => archive_plan(&content, &plan_dir)
                .map(Some)
                .map_err(|e| format!("Warning: failed to archive plan: {e}")),
            _ => Ok(None),
        };
        self.inner.plan_mode.active.store(false, Ordering::SeqCst);
        ApproveOutcome::Approved { archive }
    }

    /// Memory statistics — `(message count, total chars)`.
    pub fn memory_stats(&self) -> (usize, usize) {
        let mem = self.inner.memory.read().expect("memory lock poisoned");
        (mem.len(), mem.total_chars())
    }

    /// Classify a user `!command` for the frontend's approval modal.
    pub fn classify_shell(&self, command: &str) -> CommandVerdict {
        self.inner.shell_filter.classify(command)
    }

    /// The `/init` prompt — project-rules initialisation instructions,
    /// with an optional trailing user instruction appended.
    pub fn init_prompt(&self, extra: Option<&str>) -> String {
        app::init_prompt(extra)
    }
}
