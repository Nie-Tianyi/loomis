//! Assemble the runtime around one validated workspace and JSONL session.
//! Discover definitions before seeding the prompt. Bind child tools only
//! after obtaining the live memory handle from the selected session.
mod defaults;
mod definitions;
mod registry;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

mod vision;
use agent_oxide::deepseek::DeepSeekClient;
use agent_oxide::engine::{Agent, EngineContext};
use agent_oxide::memory::{PendingHints, SharedMemory};
use agent_oxide::observability::RunMetrics;
pub(crate) use vision::ConversationClient;

use agent_oxide::skills::SkillRegistry;
use agent_oxide::subagent::SubagentTool;

use tokio::sync::mpsc;

use agent_oxide::sandbox::SandboxConfig;

use crate::hooks::{
    PlanModeHook, PlanModeState, ProfileHook, SandboxHook, SkillHook, SystemPromptHook,
    TodoListHook,
};
use crate::runtime::BuildError;
use crate::tools::TodoItem;
use agent_oxide::engine::ResponseRouter;
use agent_oxide::sandbox::audit_logger::AuditLogger;
use agent_oxide::sandbox::resource_tracker::ResourceTracker;
use agent_oxide::sandbox::shell_filter::ShellFilter;

use agent_oxide::engine::AgentEvent;

/// Product of [`assemble`] — everything the runtime driver needs.
pub(crate) struct AgentKit {
    /// Engine transferred to the session driver at startup.
    pub agent: Agent<ConversationClient>,
    /// Live snapshot handle retained across context switches.
    pub memory: SharedMemory,
    /// Registered parent and child tool names for the frontend.
    pub tool_names: Vec<String>,
    /// Main model displayed by the frontend.
    pub model: String,
    /// Receiving half of the agent-event channel — consumed by the frontend event loop.
    pub agent_rx: mpsc::UnboundedReceiver<AgentEvent>,
    /// Clone of the sending half — for the agent handler background task.
    pub agent_tx: mpsc::UnboundedSender<AgentEvent>,
    /// Routes intervention responses to the correct requester
    /// (SandboxHook, AskUserQuestionTool, …).
    pub response_router: Arc<ResponseRouter>,
    /// Queue for user hints injected during active agent runs.
    /// Drained by the agent loop before each LLM call.
    pub pending_hints: PendingHints,
    /// Shared todo list state — written by [`TodoTool`](crate::tools::TodoTool), read by frontend status bars.
    pub todos: Arc<RwLock<Vec<TodoItem>>>,
    /// Confirmed run counters for the frontend.
    pub run_metrics: Arc<RunMetrics>,
    /// Shared plan-mode toggle between frontend and [`PlanModeHook`].
    pub plan_mode: Arc<PlanModeState>,
    /// Directory where approved plans are archived (`.loomis/plan/`).
    pub plan_dir: PathBuf,
    /// Discovered skills — read-only after startup.
    pub skill_registry: Arc<SkillRegistry>,
    /// Currently active skills — written by [`SkillTool`](crate::tools::SkillTool), read by [`SkillHook`].
    pub active_skills: agent_oxide::skills::ActiveSkills,
    /// Tool names of the registered subagent tools (definition names) —
    /// consumed by frontends to render subagent tool summaries.
    pub subagent_names: Vec<String>,
    /// Shell-command policy — the same instance backing [`SandboxHook`],
    /// exposed via [`Runtime::classify_shell`](crate::runtime::Runtime::classify_shell)
    /// so frontends can classify user `!command` invocations
    /// (Nielsen #5: error prevention).
    pub shell_filter: agent_oxide::sandbox::shell_filter::ShellFilter,
    /// Shell execution chain (env sanitisation, tree watchdog, bounded
    /// capture) — used by the driver for user `!command` runs. Policy-free;
    /// the driver classifies via [`shell_filter`](Self::shell_filter) first.
    pub shell_runner: agent_oxide::sandbox::ShellRunner,
}

/// The `/init` prompt — project-rules initialisation instructions.
///
/// Embedded via `include_str!` at compile time. Owned by the core so
/// frontends never need to read the core resource directory.
pub(crate) fn init_prompt(extra: Option<&str>) -> String {
    let init_prompt = include_str!("../prompts/init.md");
    match extra {
        Some(rest) => {
            format!("{init_prompt}\n\n### Additional instruction from the user\n\n{rest}")
        }
        None => init_prompt.to_string(),
    }
}

/// Build shared state and register hooks in execution order. Workspace
/// validation and session failures abort startup. Discovery diagnostics go
/// to the frontend only after the driver confirms the first open.
/// The returned [`AgentKit`] carries all shared state the runtime driver needs.
pub(crate) async fn assemble(
    config: &crate::CoreConfig,
    sandbox_config: &SandboxConfig,
    sessions: &mut crate::runtime::Sessions,
) -> Result<AgentKit, BuildError> {
    let workspace_root = config.workspace_root.as_path();
    let model = config.model.as_str();
    let flash_model = config.flash_model.as_str();
    let (agent_tx, agent_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let workspace =
        agent_oxide::sandbox::WorkspaceFs::new(workspace_root, &sandbox_config.filesystem)
            .map_err(|e| {
                tracing::error!(
                    path = %workspace_root.display(),
                    error = %e,
                    "Cannot create workspace",
                );
                BuildError::Workspace(e)
            })?;
    let workspace = Arc::new(workspace);
    // The driver and all tool contexts must use the same reply router.
    let response_router = Arc::new(ResponseRouter::new());
    // Decouples user hint injection from memory mutation so hints
    // never land between an assistant tool_calls message and its
    // tool results (which violates the provider API contract).
    let pending_hints = PendingHints::default();
    let plan_mode = Arc::new(PlanModeState::default());
    let plan_file_path = workspace_root.join(".loomis").join("plan.md");
    let plan_dir = workspace_root.join(".loomis").join("plan");
    let todo_state = Arc::new(RwLock::new(Vec::<TodoItem>::new()));
    let run_metrics = Arc::new(RunMetrics::new());
    let client = DeepSeekClient::new(&config.api_key);
    #[cfg(test)]
    let client = match &config.test_endpoint {
        Some(endpoint) => client.with_base_url(endpoint),
        None => client,
    };

    // Scanning both roots involves synchronous directory and file reads.
    let root = workspace_root.to_owned();
    let definitions::Definitions {
        skills: skill_registry,
        subagents: subagent_registry,
        diagnostics,
    } = tokio::task::spawn_blocking(move || definitions::discover(&root))
        .await
        .map_err(|error| {
            BuildError::Engine(agent_oxide::AgentError::Memory(format!(
                "discover definitions: {error}"
            )))
        })?;
    sessions.startup_diagnostics = diagnostics;
    let active_skills: agent_oxide::skills::ActiveSkills = Arc::new(RwLock::new(HashMap::new()));
    let mut registry = registry::parent_tools(
        workspace,
        workspace_root,
        sandbox_config,
        plan_mode.clone(),
        todo_state.clone(),
        skill_registry.clone(),
        active_skills.clone(),
    );
    let children = definitions::select_children(&registry, &subagent_registry);
    let subagent_names: Vec<_> = children.iter().map(|child| child.name.clone()).collect();
    let mut tool_names = registry
        .iter()
        .map(|(name, _)| name.to_string())
        .collect::<Vec<_>>();
    tool_names.extend(subagent_names.iter().cloned());
    tool_names.sort_unstable();
    let system_prompt_hook = SystemPromptHook::new(
        workspace_root.to_path_buf(),
        tool_names.clone(),
        skill_registry.clone(),
        Arc::new(subagent_registry.clone()),
    );
    let (system_prompt_hook, initial) = tokio::task::spawn_blocking(move || {
        let initial = system_prompt_hook.initial_messages();
        (system_prompt_hook, initial)
    })
    .await
    .map_err(|e| BuildError::Engine(agent_oxide::AgentError::Memory(e.to_string())))?;
    // Keep the fresh workspace seed separate from any resumed conversation.
    sessions.initial = initial;
    let resume = config
        .resume
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| {
            BuildError::Engine(agent_oxide::AgentError::Memory(
                "Expected a session UUID".into(),
            ))
        })?;
    let session = sessions
        .open(resume)
        .await
        .map_err(|error| BuildError::Engine(error.into()))?;
    let memory = session.shared_memory();

    // Finish building every child against the immutable parent registry
    // before registering the first one, independent of discovery order.
    let child_tools: Vec<_> = children
        .into_iter()
        .map(|definition| {
            SubagentTool::new(
                client.clone(),
                definition,
                &registry,
                memory.clone(),
                flash_model,
            )
        })
        .collect();
    for tool in child_tools {
        registry.register(Arc::new(tool));
    }
    let registry = Arc::new(registry);

    let shell_filter = ShellFilter::from_config(sandbox_config);
    // Execution chain for user `!command` runs — same config as the
    // ShellTool's own runner (both built from sandbox_config).
    let shell_runner = agent_oxide::sandbox::ShellRunner::new(
        workspace_root.to_path_buf(),
        sandbox_config.shell.clone(),
    );
    let resource_tracker = Arc::new(ResourceTracker::new(sandbox_config));
    let audit_logger = Arc::new(AuditLogger::new(sandbox_config, workspace_root));

    // PlanModeHook — restricts tools in plan mode, injects plan-mode prompt.
    let plan_mode_hook = PlanModeHook::new(
        plan_mode.clone(),
        plan_file_path,
        workspace_root.to_path_buf(),
        subagent_registry,
    );

    // SandboxHook — shell approval, resource tracking, audit logging
    let approval_hook = SandboxHook::new(shell_filter.clone(), resource_tracker, audit_logger);

    // MicroCompactHook — clears old tool output content
    let micro_compact = crate::hooks::micro_compact();

    // MacroCompactHook — LLM summarisation when over budget.
    // Both hooks use the main provider with the configured Flash model.
    let macro_compact = agent_oxide::compact::MacroCompactHook::new(
        flash_model,
        agent_oxide::compact::DEFAULT_COMPACT_TOKEN_LIMIT,
        agent_oxide::compact::DEFAULT_KEEP_LAST_N,
    )
    .with_instructions(crate::hooks::SUMMARY_INSTRUCTIONS);

    // ProfileHook — collects user behaviour signals across sessions,
    // periodically synthesises them via flash-model LLM, and injects
    // a [PROFILE] System message so the agent personalises responses.
    let profile_hook = ProfileHook::new(workspace_root.to_path_buf(), flash_model.to_string());

    let todo_list_hook = TodoListHook::new(todo_state.clone());
    // Changes are confirmed in registration order. Clear eligible outputs
    // before summarizing. The more volatile todo prompt follows compaction.
    let hooks: Vec<Box<dyn agent_oxide::engine::AgentHook>> = vec![
        // Insert at the pre-input boundary before any prompt edits move it.
        Box::new(sessions.shell_context.clone()),
        Box::new(system_prompt_hook),
        Box::new(SkillHook::new(active_skills.clone())),
        Box::new(plan_mode_hook),
        Box::new(profile_hook),
        Box::new(micro_compact),
        Box::new(macro_compact),
        Box::new(todo_list_hook),
        Box::new(approval_hook),
    ];

    let titles = config
        .auto_title
        .then(|| sessions.configure_titles(client.clone(), flash_model));
    let mut builder =
        EngineContext::from_session(ConversationClient(client), session, registry, model);
    if let Some(observer) = titles {
        builder = builder.observer(observer);
    }
    let context = builder
        .response_router(response_router.clone())
        .cancellation(sessions.stop.subscribe())
        .hooks(hooks)
        .metrics(run_metrics.clone())
        .observer(Arc::new(agent_oxide::observability::TracingObserver))
        .max_steps(999)
        .max_retries(3)
        .streaming(true)
        .pending_hints(pending_hints.clone())
        .build()
        .map_err(BuildError::Engine)?;

    tracing::info!(%model,tools=tool_names.len(),hooks=context.hooks.len(),"Coding agent assembled");
    let agent = Agent::new(context);

    Ok(AgentKit {
        agent,
        memory,
        tool_names,
        model: model.to_string(),
        agent_rx,
        agent_tx,
        response_router,
        pending_hints,
        todos: todo_state,
        run_metrics,
        plan_mode,
        plan_dir,
        skill_registry,
        active_skills,
        subagent_names,
        shell_filter,
        shell_runner,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::tools::ToolRegistry;

    /// Exercise the local engine integration without activating snapshot hooks,
    /// a network client request, or production session switching.
    #[tokio::test]
    async fn in_ram_session_restores_input_after_step_limit() {
        use agent_oxide::{events::EventKind, in_ram::InRAMStore, persistence::Session};
        // A zero-step run terminates after recording its user turn.
        let store = Arc::new(InRAMStore::new());
        let session = Session::create(store.clone()).await.unwrap();
        let id = session.id();
        let context = EngineContext::from_session(
            DeepSeekClient::new("unused"),
            session,
            Arc::new(ToolRegistry::new()),
            "offline",
        )
        .max_steps(0)
        .build()
        .map_err(BuildError::Engine)
        .unwrap();
        let agent = Agent::new(context);
        assert!(matches!(
            agent.run("local input").await,
            Err(agent_oxide::AgentError::MaxStepsReached(0))
        ));
        agent.close().await.unwrap();
        let trajectory = agent_oxide::persistence::load_trajectory(store.as_ref(), id.clone())
            .await
            .unwrap();
        assert!(matches!(
            trajectory.events().last().unwrap().1.kind,
            EventKind::RunFinished { succeeded: false }
        ));
        let restored = Session::open(store, id).await.unwrap();
        assert_eq!(restored.memory().messages()[0].content, "local input");
        restored.close().await.unwrap();
    }
}
