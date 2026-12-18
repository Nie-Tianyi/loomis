//! Agent assembly — wires all components together.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agent_oxide::deepseek::DeepSeekClient;
use agent_oxide::engine::{Agent, EngineContext};
use agent_oxide::memory::{PendingHints, SharedMemory};
use agent_oxide::observability::RunMetrics;

use agent_oxide::skills::SkillRegistry;
use agent_oxide::subagent::{SubagentRegistry, SubagentTool};
use agent_oxide::tools::ToolRegistry;
use tokio::sync::mpsc;

use agent_oxide::sandbox::SandboxConfig;

use crate::hooks::{
    PlanModeHook, PlanModeState, ProfileHook, SandboxHook, SkillHook, SystemPromptHook,
    TodoListHook,
};
use crate::runtime::BuildError;
use crate::tools::{
    AskUserQuestionTool, CalculatorTool, EditTool, EnterPlanModeTool, ExitPlanModeTool, GlobTool,
    GrepTool, LsTool, ReadTool, ShellTool, SkillTool, TodoItem, TodoTool, WriteTool,
};
use agent_oxide::engine::ResponseRouter;
use agent_oxide::sandbox::audit_logger::AuditLogger;
use agent_oxide::sandbox::resource_tracker::ResourceTracker;
use agent_oxide::sandbox::shell_filter::ShellFilter;

use agent_oxide::engine::AgentEvent;

/// Product of [`assemble`] — everything the runtime driver needs.
pub(crate) struct AgentKit {
    pub agent: Agent<DeepSeekClient>,
    pub memory: SharedMemory,
    pub tool_names: Vec<String>,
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
    /// Shared todo list state — written by [`TodoTool`], read by frontend status bars.
    pub todos: Arc<RwLock<Vec<TodoItem>>>,
    /// Confirmed run counters for the frontend.
    pub run_metrics: Arc<RunMetrics>,
    /// Shared plan-mode toggle between frontend and [`PlanModeHook`].
    pub plan_mode: Arc<PlanModeState>,
    /// Directory where approved plans are archived (`.loomis/plan/`).
    pub plan_dir: PathBuf,
    /// Discovered skills — read-only after startup.
    pub skill_registry: Arc<SkillRegistry>,
    /// Currently active skills — written by [`SkillTool`], read by [`SkillHook`].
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

/// Seed default skills into `.loomis/skills/` if no `.md` files exist there.
///
/// Idempotent: if the directory already contains any `.md` files (user-created
/// or previously seeded), this function is a no-op. Missing directories are
/// created on demand.
///
/// Embedded content comes from `include_str!()` at compile time, so the binary
/// is self-contained — no runtime file reads.
fn seed_default_skills(workspace_root: &Path) {
    let skills_dir = workspace_root.join(".loomis").join("skills");

    // Check if any .md files already exist. If so, the user has intentionally
    // authored (or previously seeded) skills — don't touch anything.
    if skills_dir.exists() {
        let has_md = std::fs::read_dir(&skills_dir)
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.path().extension().is_some_and(|ext| ext == "md"))
            })
            .unwrap_or(false);
        if has_md {
            tracing::debug!(
                dir = %skills_dir.display(),
                "Skills already exist, skipping seed",
            );
            return;
        }
    }

    // Create the directory (idempotent).
    if let Err(e) = std::fs::create_dir_all(&skills_dir) {
        tracing::error!(
            dir = %skills_dir.display(),
            error = %e,
            "Failed to create skills directory",
        );
        return;
    }

    // Write the embedded default skill.
    let seed_path = skills_dir.join("skill-generator.md");
    let content = include_str!("../skills/skill-generator.md");

    match std::fs::write(&seed_path, content) {
        Ok(()) => tracing::info!(
            path = %seed_path.display(),
            "Seeded default skill-generator skill",
        ),
        Err(e) => tracing::error!(
            path = %seed_path.display(),
            error = %e,
            "Failed to seed default skill",
        ),
    }
}

/// Seed the default subagent definition into `.loomis/subagents/` if no
/// `.md` files exist there.
///
/// Idempotent, same policy as [`seed_default_skills`]: if the directory
/// already contains any `.md` files (user-created or previously seeded),
/// this function is a no-op. Subagent tools are fully driven by
/// `subagents/*.md` definitions (one tool per definition, named after its
/// `name` field) — this seed guarantees the default read-only
/// `investigator` is present on first run.
fn seed_default_subagents(workspace_root: &Path) {
    let subagents_dir = workspace_root.join(".loomis").join("subagents");

    // Check if any .md files already exist. If so, the user has intentionally
    // authored (or previously seeded) definitions — don't touch anything.
    if subagents_dir.exists() {
        let has_md = std::fs::read_dir(&subagents_dir)
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.path().extension().is_some_and(|ext| ext == "md"))
            })
            .unwrap_or(false);
        if has_md {
            tracing::debug!(
                dir = %subagents_dir.display(),
                "Subagent definitions already exist, skipping seed",
            );
            return;
        }
    }

    // Create the directory (idempotent).
    if let Err(e) = std::fs::create_dir_all(&subagents_dir) {
        tracing::error!(
            dir = %subagents_dir.display(),
            error = %e,
            "Failed to create subagents directory",
        );
        return;
    }

    // Write the embedded default definition.
    let seed_path = subagents_dir.join("investigator.md");
    let content = include_str!("../subagents/investigator.md");

    match std::fs::write(&seed_path, content) {
        Ok(()) => tracing::info!(
            path = %seed_path.display(),
            "Seeded default investigator subagent",
        ),
        Err(e) => tracing::error!(
            path = %seed_path.display(),
            error = %e,
            "Failed to seed default subagent",
        ),
    }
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

/// Assemble a fully-wired agent with all channels, tools, and hooks.
///
/// Crate-internal — frontends obtain the result via [`Runtime::build`]
/// (crate::runtime::Runtime::build).
///
/// # Assembly order
///
/// ```text
/// 1. Channels           — agent_tx/agent_rx, response_router
/// 2. Sandbox components — workspace, shell filter, resource tracker, audit
/// 3. Skills             — discover from .loomis/skills/ and ~/.loomis/skills/
/// 4. Tools              — file ops → subagent → meta → skill (see build_tool_registry)
/// 5. LLM clients        — DeepSeek, subagent, profile, compaction
/// 6. Hooks              — 9 hooks in registration order
/// 7. Engine context     — wire everything into Agent + EngineContext
/// ```
///
/// The returned [`AgentKit`] carries all shared state the runtime driver needs.
pub(crate) async fn assemble(
    config: &crate::CoreConfig,
    sandbox_config: &SandboxConfig,
    sessions: &mut crate::runtime::Sessions,
) -> Result<AgentKit, BuildError> {
    let workspace_root = config.workspace_root.as_path();
    let model = config.model.as_str();
    let flash_model = config.flash_model.as_str();
    // Own the config here so `clone()` below dereferences to the value
    // type (a `&T.clone()` would clone the reference).

    // ── Channels ──────────────────────────────────────────────
    let (agent_tx, agent_rx) = mpsc::unbounded_channel::<AgentEvent>();

    // ── Workspace filesystem ─────────────────────────────────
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

    // ── Shared intervention response router ───────────────────
    // Must be created before tools — AskUserQuestionTool needs it.
    let response_router = Arc::new(ResponseRouter::new());

    // ── Pending hints queue ────────────────────────────────────
    // Decouples user hint injection from memory mutation so hints
    // never land between an assistant tool_calls message and its
    // tool results (which violates the provider API contract).
    let pending_hints = PendingHints::default();

    // ── Plan mode state ───────────────────────────────────────
    // Created before tools so EnterPlanModeTool / ExitPlanModeTool
    // can be registered and included in tool_names.
    let plan_mode = Arc::new(PlanModeState::default());
    let plan_file_path = workspace_root.join(".loomis").join("plan.md");
    let plan_dir = workspace_root.join(".loomis").join("plan");

    // ── Seed default skills ──────────────────────────────────
    // If no skills exist yet, seed the default "skill-generator"
    // skill so the user immediately has guidance on creating new skills.
    seed_default_skills(workspace_root);

    // ── Skills ────────────────────────────────────────────────
    // Discover skills from project and user directories.
    let skill_search_paths = vec![
        workspace_root.join(".loomis").join("skills"),
        dirs_fallback().join(".loomis").join("skills"),
    ];
    let skill_registry = Arc::new(SkillRegistry::discover(&skill_search_paths));
    let active_skills: agent_oxide::skills::ActiveSkills = Arc::new(RwLock::new(HashMap::new()));

    // ── Subagents ─────────────────────────────────────────────
    // Seed the default investigator definition, then discover Markdown
    // definitions from project and user directories. Each definition
    // becomes one tool named after its `name` field. Discover never
    // fails — bad files are warned and skipped, missing dirs are empty.
    seed_default_subagents(workspace_root);
    let subagent_search_paths = vec![
        workspace_root.join(".loomis").join("subagents"),
        dirs_fallback().join(".loomis").join("subagents"),
    ];
    let subagent_registry = SubagentRegistry::discover(&subagent_search_paths);

    // ── Tool registry ────────────────────────────────────────
    let mut registry = ToolRegistry::new();

    // Shared todo-list state — the TodoTool writes it, frontends read it.
    let todo_state = Arc::new(RwLock::new(Vec::<TodoItem>::new()));

    registry.register(Arc::new(CalculatorTool));
    registry.register(Arc::new(ReadTool::new(workspace.clone())));
    registry.register(Arc::new(EditTool::new(workspace.clone())));
    registry.register(Arc::new(WriteTool::new(workspace.clone())));
    registry.register(Arc::new(GlobTool::new(workspace.clone())));
    registry.register(Arc::new(GrepTool::new(workspace.clone())));
    registry.register(Arc::new(LsTool::new(workspace.clone())));
    registry.register(Arc::new(ShellTool::new(
        workspace_root.to_path_buf(),
        sandbox_config,
    )));

    // ── Memory ───────────────────────────────────────────────

    // ── Run metrics ──────────────────────────
    let run_metrics = Arc::new(RunMetrics::new());

    // ── LLM Clients ─────────────────────────────────────────────
    let client = DeepSeekClient::new(&config.api_key);
    #[cfg(test)]
    let client = match &config.test_endpoint {
        Some(endpoint) => client.with_base_url(endpoint),
        None => client,
    };
    let subagent_client = client.clone(); // clone before client is moved into EngineContext
    let profile_client = client.clone(); // clone for ProfileHook synthesis
    let compact_client = client.clone();

    // ── Subagent tools are registered below, after the parent tool set is
    // complete — the parent registry handed to SubagentTool::new must not
    // contain subagent tools (recursion is prevented by construction).

    // AskUserQuestionTool — lets the LLM ask the user questions.
    let ask_tool = AskUserQuestionTool::new(response_router.clone(), agent_tx.clone());
    registry.register(Arc::new(ask_tool));

    // TodoTool — lets the LLM manage a structured task list (plan).
    let todo_tool = TodoTool::new(todo_state.clone());
    registry.register(Arc::new(todo_tool));

    // EnterPlanModeTool — lets the LLM activate plan mode autonomously.
    let enter_plan_tool = EnterPlanModeTool::new(plan_mode.clone(), plan_file_path.clone());
    registry.register(Arc::new(enter_plan_tool));

    // ExitPlanModeTool — lets the LLM present the plan for user approval
    // and deactivate plan mode. On approval, archives the plan to .loomis/plan/.
    let exit_plan_tool = ExitPlanModeTool::new(
        plan_mode.clone(),
        plan_file_path.clone(),
        plan_dir.clone(),
        response_router.clone(),
        agent_tx.clone(),
    );
    registry.register(Arc::new(exit_plan_tool));

    // SkillTool — lets the LLM load named skill instructions.
    registry.register(Arc::new(SkillTool::new(
        skill_registry.clone(),
        active_skills.clone(),
    )));
    // ── Subagent tools (Markdown-defined; one tool per definition) ──
    // Registered after all parent tools so the registry handed to
    // SubagentTool::new contains no subagent tools (the framework's
    // recursion-prevention contract). Definitions without a `model`
    // field fall back to `flash_model` — the same "subagents run on the
    // cheap model" behaviour as before 0.7.0.
    let mut subagent_names: Vec<String> = Vec::new();
    // Parent tools need the live read handle before registering subagents.
    let mut names = registry
        .iter()
        .map(|(name, _)| name.to_string())
        .collect::<Vec<_>>();
    names.extend(
        subagent_registry
            .list()
            .iter()
            .filter(|d| !registry.has(&d.name))
            .map(|d| d.name.clone()),
    );
    let system_prompt_hook = SystemPromptHook::new(
        workspace_root.to_path_buf(),
        names,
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
    let session = if let Some(value) = &config.resume {
        let id = value.parse().map_err(|_| {
            BuildError::Engine(agent_oxide::AgentError::Memory(
                "Expected a session UUID".into(),
            ))
        })?;
        agent_oxide::persistence::Session::open(sessions.store.clone(), id).await
    } else {
        agent_oxide::persistence::Session::create_with_messages(
            sessions.store.clone(),
            sessions.initial.clone(),
        )
        .await
    }
    .map_err(|error| BuildError::Engine(error.into()))?;
    let memory = session.shared_memory();
    for def in subagent_registry.list() {
        if registry.has(&def.name) {
            tracing::warn!(
                name = %def.name,
                "subagent definition skipped — a parent tool with this name already exists",
            );
            continue;
        }
        let tool = SubagentTool::new(
            subagent_client.clone(),
            def.clone(),
            &registry,
            memory.clone(),
            flash_model,
        );
        registry.register(Arc::new(tool));
        subagent_names.push(def.name.clone());
    }

    let tool_names: Vec<String> = registry.iter().map(|(n, _)| n.to_string()).collect();
    let registry = Arc::new(registry);

    // ── Sandbox components ────────────────────────────────────
    let shell_filter = ShellFilter::from_config(sandbox_config);
    // Execution chain for user `!command` runs — same config as the
    // ShellTool's own runner (both built from sandbox_config).
    let shell_runner = agent_oxide::sandbox::ShellRunner::new(
        workspace_root.to_path_buf(),
        sandbox_config.shell.clone(),
    );
    let resource_tracker = Arc::new(ResourceTracker::new(sandbox_config));
    let audit_logger = Arc::new(AuditLogger::new(sandbox_config, workspace_root));

    // ── Hooks ─────────────────────────────────────────────────

    // PlanModeHook — restricts tools in plan mode, injects plan-mode prompt.
    let plan_mode_hook = PlanModeHook::new(
        plan_mode.clone(),
        plan_file_path.clone(),
        workspace_root.to_path_buf(),
        subagent_registry.clone(),
    );

    // SandboxHook — shell approval, resource tracking, audit logging
    let approval_hook = SandboxHook::new(
        shell_filter.clone(),
        resource_tracker,
        audit_logger,
        response_router.clone(),
    );
    approval_hook.set_agent_tx(agent_tx.clone());

    // MicroCompactHook — clears old tool output content
    let micro_compact = agent_oxide::compact::MicroCompactHook::new(
        agent_oxide::compact::DEFAULT_KEEP_RECENT_TOOL_OUTPUTS,
        agent_oxide::compact::DEFAULT_COMPACT_ELIGIBLE_TOOLS
            .iter()
            .map(|s| s.to_string())
            .collect(),
    );

    // MacroCompactHook — LLM summarisation when over budget.
    // Blocks the agent task via agent_oxide::engine::block_on (separate thread from the frontend).
    let macro_compact = agent_oxide::compact::MacroCompactHook::new(
        flash_model.to_string(),
        agent_oxide::compact::DEFAULT_COMPACT_TOKEN_LIMIT,
        agent_oxide::compact::DEFAULT_KEEP_LAST_N,
        compact_client,
    );

    // ProfileHook — collects user behaviour signals across sessions,
    // periodically synthesises them via flash-model LLM, and injects
    // a [PROFILE] System message so the agent personalises responses.
    let profile_hook = ProfileHook::new(
        workspace_root.to_path_buf(),
        flash_model.to_string(),
        profile_client,
    );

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

    // ── Engine context (via builder) ─────────────────────────
    let context = EngineContext::from_session(client, session, registry, model)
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

// ── Helpers ──────────────────────────────────────────────────────────────────────

/// Best-effort home directory — `HOME` on Unix, `USERPROFILE` on Windows.
fn dirs_fallback() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Ok(dir) = std::env::var("USERPROFILE") {
            return std::path::PathBuf::from(dir);
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(dir) = std::env::var("HOME") {
            return std::path::PathBuf::from(dir);
        }
    }
    std::path::PathBuf::from(".")
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::skills::SkillRegistry;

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

    #[test]
    fn test_seeds_when_no_skills_exist() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_skills(tmp.path());
        let seeded = tmp
            .path()
            .join(".loomis")
            .join("skills")
            .join("skill-generator.md");
        assert!(seeded.exists(), "seed file should be created");
        let content = std::fs::read_to_string(&seeded).unwrap();
        assert!(content.contains("name: skill-generator"));
        assert!(content.contains("YAML frontmatter"));
    }

    #[test]
    fn test_idempotent_when_skills_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let skills_dir = tmp.path().join(".loomis").join("skills");
        std::fs::create_dir_all(&skills_dir).unwrap();
        // Create a user skill.
        std::fs::write(
            skills_dir.join("my-skill.md"),
            "---\nname: my-skill\ndescription: User skill.\n---\nBody.",
        )
        .unwrap();

        seed_default_skills(tmp.path());

        // The default skill should NOT overwrite the user's skill.
        let user_skill = std::fs::read_to_string(skills_dir.join("my-skill.md")).unwrap();
        assert!(user_skill.contains("name: my-skill"));
        // The seed file should not exist because .md files already existed.
        assert!(
            !skills_dir.join("skill-generator.md").exists(),
            "seed file should not be created when skills already exist"
        );
    }

    #[test]
    fn test_idempotent_when_directory_missing() {
        // No .loomis/ directory at all — seed should create it.
        let tmp = tempfile::tempdir().unwrap();
        let looms_dir = tmp.path().join(".loomis");
        assert!(!looms_dir.exists(), "precondition: no .loomis dir");

        seed_default_skills(tmp.path());

        assert!(looms_dir.exists(), ".loomis should be created");
        assert!(
            looms_dir.join("skills").join("skill-generator.md").exists(),
            "seed file should be created"
        );
    }

    #[test]
    fn test_seeded_skill_discovered_by_registry() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_skills(tmp.path());
        let paths = vec![tmp.path().join(".loomis").join("skills")];
        let reg = SkillRegistry::discover(&paths);
        assert_eq!(reg.list().len(), 1);
        let skill = reg.by_name("skill-generator").unwrap();
        assert_eq!(skill.name, "skill-generator");
        assert!(!skill.content.is_empty());
        assert!(skill.content.contains("YAML frontmatter"));
    }

    #[test]
    fn test_subagent_seeds_when_empty() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_subagents(tmp.path());
        let seeded = tmp
            .path()
            .join(".loomis")
            .join("subagents")
            .join("investigator.md");
        assert!(seeded.exists(), "seed file should be created");
        let content = std::fs::read_to_string(&seeded).unwrap();
        assert!(content.contains("name: investigator"));
    }

    #[test]
    fn test_subagent_seed_idempotent_when_files_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let subagents_dir = tmp.path().join(".loomis").join("subagents");
        std::fs::create_dir_all(&subagents_dir).unwrap();
        // Create a user definition.
        std::fs::write(
            subagents_dir.join("my-agent.md"),
            "---\nname: my-agent\ndescription: User agent.\ntools: [read]\n---\nBody.",
        )
        .unwrap();

        seed_default_subagents(tmp.path());

        // The user's definition must not be overwritten.
        let user_def = std::fs::read_to_string(subagents_dir.join("my-agent.md")).unwrap();
        assert!(user_def.contains("name: my-agent"));
        // The seed file should not exist because .md files already existed.
        assert!(
            !subagents_dir.join("investigator.md").exists(),
            "seed file should not be created when definitions already exist"
        );
    }

    #[test]
    fn test_subagent_seed_creates_missing_dir() {
        // No .loomis/ directory at all — seed should create it.
        let tmp = tempfile::tempdir().unwrap();
        let looms_dir = tmp.path().join(".loomis");
        assert!(!looms_dir.exists(), "precondition: no .loomis dir");

        seed_default_subagents(tmp.path());

        assert!(looms_dir.exists(), ".loomis should be created");
        assert!(
            looms_dir.join("subagents").join("investigator.md").exists(),
            "seed file should be created"
        );
    }

    #[test]
    fn test_seeded_subagent_discovered_by_registry() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_subagents(tmp.path());
        let paths = vec![tmp.path().join(".loomis").join("subagents")];
        let reg = SubagentRegistry::discover(&paths);
        assert_eq!(reg.list().len(), 1);
        let def = reg.by_name("investigator").unwrap();
        assert_eq!(def.name, "investigator");
        assert_eq!(def.tools, vec!["read", "ls", "glob", "grep", "calculator"]);
        assert!(!def.system_prompt.is_empty());
    }
}
