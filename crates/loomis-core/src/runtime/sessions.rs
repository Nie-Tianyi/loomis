//! JSONL session driver. Commands are ordered on the driver channel, while
//! blocking approvals run outside the Tokio worker pool. The engine alone
//! publishes normal terminal events. Session replies never impersonate a run.

use super::*;
use agent_oxide::{
    events::SessionId,
    jsonl::JsonlStore,
    persistence::{Session, SessionQuery, SessionStore},
};
use std::num::NonZeroUsize;
use tokio::{sync::watch, task::JoinHandle};

/// Asynchronous reply consumed by the frontend after draining engine events.
#[derive(Debug)]
pub enum SessionNotice {
    /// An active session is available. Rebuild the display from its memory.
    Opened(String),
    /// Writer confirmed a barrier or name change.
    Saved(String),
    /// The skill instructions are confirmed in the active context.
    SkillLoaded(String),
    /// Stable UUIDs and optional display titles for the picker.
    Listed(Vec<(String, Option<String>)>),
    /// No successful transition should be displayed.
    Error(String),
}

/// Controls shared with the context during explicit integration runs.
pub(crate) struct Sessions {
    /// Only the configured directory may supply a legacy file.
    directory: PathBuf,
    /// Fresh workspace instructions for /new, independent of startup restore.
    pub(crate) initial: Vec<agent_oxide::Message>,
    /// Session namespace selected by configuration.
    pub(crate) store: Arc<JsonlStore>,
    /// Set before waiting for the old run, reset only after it drains.
    pub(crate) stop: watch::Sender<bool>,
    /// Session-management result sender.
    replies: mpsc::UnboundedSender<SessionNotice>,
    /// Nonblocking receiver owned by the frontend.
    notices: Mutex<mpsc::UnboundedReceiver<SessionNotice>>,
}
impl Sessions {
    /// Allocate channels without creating a session or a file.
    pub(super) fn new(directory: PathBuf) -> Self {
        let (replies, notices) = mpsc::unbounded_channel();
        Self {
            store: Arc::new(JsonlStore::new(&directory)),
            directory,
            initial: Vec::new(),
            stop: watch::channel(false).0,
            replies,
            notices: Mutex::new(notices),
        }
    }

    /// Poll once without touching the store.
    pub(super) fn receive(&self) -> Option<SessionNotice> {
        self.notices.lock().ok()?.try_recv().ok()
    }

    /// A disconnected display cannot affect storage confirmation.
    pub(super) fn notify(&self, notice: SessionNotice) {
        if self.replies.send(notice).is_err() {
            tracing::debug!("session reply receiver closed")
        }
    }

    /// Page through metadata on the driver. IDs remain independent of display titles.
    async fn list(&self) -> Result<SessionNotice, String> {
        let mut after = None;
        let mut threads = Vec::new();
        loop {
            let page = self
                .store
                .list_sessions(SessionQuery {
                    after,
                    limit: NonZeroUsize::new(64).unwrap_or(NonZeroUsize::MIN),
                })
                .await
                .map_err(|error| error.to_string())?;
            for metadata in page.sessions {
                let title = match metadata.origin {
                    agent_oxide::persistence::HistoryOrigin::LegacyJson { source, .. } => {
                        Some(format!(
                            "{} (imported, partial history)",
                            metadata.title.unwrap_or(source)
                        ))
                    }
                    agent_oxide::persistence::HistoryOrigin::Masked => continue,
                    agent_oxide::persistence::HistoryOrigin::Native => metadata.title,
                };
                threads.push((metadata.id.as_str().to_owned(), title));
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        threads.reverse();
        Ok(SessionNotice::Listed(threads))
    }
}

/// Signal a cooperative stop and release outstanding intervention waiters.
/// Do not switch memory until all dispatched tools and terminal commits return.
async fn drain(
    inner: &RuntimeInner,
    sessions: &Sessions,
    current: &mut Option<JoinHandle<()>>,
) -> Result<(), String> {
    if let Some(task) = current.take() {
        sessions.stop.send_replace(true);
        inner.response_router.suspend();
        let outcome = task.await;
        inner.response_router.resume();
        sessions.stop.send_replace(false);
        outcome.map_err(|error| format!("run interrupted: {error}"))?;
    }
    Ok(())
}

/// Parse saved prompts before handing off the current session. A malformed
/// imported todo block must leave the old session and its UI state usable.
struct SavedTools {
    /// Restored task list.
    todos: Vec<TodoItem>,
    /// Activated skills keyed by their saved name.
    active: std::collections::HashMap<String, String>,
    /// Whether the workspace is in read-only planning mode.
    plan: bool,
}

impl SavedTools {
    /// Resolve anonymous legacy skills only when their exact body still exists.
    fn read(inner: &RuntimeInner, snapshot: &Memory) -> Result<Self, String> {
        let mut todos = Vec::new();
        let mut active = std::collections::HashMap::new();
        let mut plan = false;
        for msg in snapshot
            .messages()
            .iter()
            .filter(|m| m.role == Role::System)
        {
            plan |= msg.content.starts_with(crate::hooks::PLAN_MODE_MARKER);
            if let Some(json) = msg.content.strip_prefix(crate::tools::TODO_MARKER) {
                todos = serde_json::from_str(json.trim())
                    .map_err(|e| format!("Invalid saved todo list: {e}"))?;
            }
            if let Some((name, content)) = agent_oxide::skills::SkillHook::saved_skill(msg) {
                active.insert(name, content.to_owned());
            } else if let Some(body) = msg.content.strip_prefix("[SKILL]\n\n")
                && let Some(skill) = inner
                    .skill_registry
                    .list()
                    .iter()
                    .find(|skill| skill.content == body)
            {
                active.insert(skill.name.clone(), body.into());
            }
        }
        Ok(Self {
            todos,
            active,
            plan,
        })
    }
    /// Swap all shared state without holding guards across asynchronous work.
    fn install(self, inner: &RuntimeInner) -> Result<(), String> {
        let Self {
            todos,
            active,
            plan,
        } = self;
        let mut tasks = inner.todos.write().map_err(|_| "todo lock poisoned")?;
        let mut skills = inner
            .active_skills
            .write()
            .map_err(|_| "skill lock poisoned")?;
        *tasks = todos;
        *skills = active;
        inner.plan_mode.active.store(plan, Ordering::SeqCst);
        Ok(())
    }
}

/// Apply the skill immediately through the same patch as the model's SkillTool.
async fn load_skill(
    inner: &RuntimeInner,
    agent: &mut Agent<DeepSeekClient>,
    name: String,
) -> Result<SessionNotice, String> {
    use agent_oxide::AgentHook;
    let skill = inner
        .skill_registry
        .by_name(&name)
        .ok_or_else(|| format!("Unknown skill {name}"))?;
    let mut proposed = inner
        .active_skills
        .read()
        .map_err(|_| "skill lock poisoned")?
        .clone();
    proposed.insert(name.clone(), skill.content.clone());
    let hook = agent_oxide::skills::SkillHook::new(Arc::new(RwLock::new(proposed.clone())));
    let snapshot = agent.memory().read().map_err(|e| e.to_string())?;
    if let Some(edit) = hook
        .context_patch(&snapshot)
        .await
        .map_err(|e| e.to_string())?
    {
        agent.apply_patch(edit).await.map_err(|e| e.to_string())?;
    }
    *inner
        .active_skills
        .write()
        .map_err(|_| "skill lock poisoned")? = proposed;
    Ok(SessionNotice::SkillLoaded(name))
}

/// The TUI has already obtained approval. The driver checks hard denials
/// again and awaits the bounded command before processing a handoff.
async fn run_shell(
    inner: &RuntimeInner,
    agent: &mut Agent<DeepSeekClient>,
    command: String,
) -> Result<(), String> {
    use agent_oxide::provider::{ToolCall, ToolCallFunction, ToolCallKind};
    if let CommandVerdict::Blocked { reason } = inner.shell_filter.classify(&command) {
        return Err(reason);
    }
    let call = ToolCall {
        index: 0,
        id: format!("shell-{}", agent_oxide::events::MessageId::fresh()),
        kind: ToolCallKind::Function,
        function: ToolCallFunction {
            name: "shell".into(),
            arguments: serde_json::json!({"command":command}).to_string(),
        },
    };
    let runner = inner.shell_runner.clone();
    agent
        .run_user_tool(
            call,
            async move {
                tokio::task::spawn_blocking(move || execute_shell_command(&runner, &command))
                    .await
                    .map_err(|e| format!("Shell task interrupted: {e}"))?
            },
            &inner.agent_tx,
        )
        .await
        .map_err(|e| e.to_string())
}

/// Own the agent and ensure the final close is awaited even after a driver error.
pub(super) async fn drive(
    inner: &RuntimeInner,
    sessions: &Sessions,
    agent: Agent<DeepSeekClient>,
    mut commands: mpsc::UnboundedReceiver<RuntimeCommand>,
) -> Result<(), String> {
    let mut agent = Arc::new(agent);
    let mut current: Option<JoinHandle<()>> = None;
    let driving: Result<(), String> = async {
        let snapshot = agent.memory().read().map_err(|error| error.to_string())?;
        SavedTools::read(inner, &snapshot)?.install(inner)?;
        drop(snapshot);
        sessions.notify(SessionNotice::Opened(agent.session_id().as_str().into()));
        // Accept approvals while a run owns the context. Defer external edits
        // until the run finishes, and drain those edits before any handoff.
        let mut pending = std::collections::VecDeque::new();
        loop {
            let command = if let Some(task) = current.as_mut() {
                tokio::select! {
                    result=task=>{
                        current=None;
                        result.map_err(|e:tokio::task::JoinError|e.to_string())?;
                        continue;
                    }
                    incoming=commands.recv()=>incoming,
                }
            } else if let Some(queued) = pending.pop_front() {
                Some(queued)
            } else {
                commands.recv().await
            };
            let Some(command) = command else {
                break;
            };
            if current.is_some()
                && matches!(
                    command,
                    RuntimeCommand::LoadSkill(_) | RuntimeCommand::RunShell(_)
                )
            {
                pending.push_back(command);
                continue;
            }
            if matches!(
                command,
                RuntimeCommand::Shutdown
                    | RuntimeCommand::CancelGeneration
                    | RuntimeCommand::ClearContext
                    | RuntimeCommand::ClearConversation
                    | RuntimeCommand::ImportLegacy(_)
                    | RuntimeCommand::OpenSession(_)
                    | RuntimeCommand::RunAgent(_)
            ) {
                let interrupted = current.is_some();
                drain(inner, sessions, &mut current).await?;
                if interrupted && !pending.is_empty() {
                    pending.push_back(command);
                    continue;
                }
            }
            let response = match command {
                RuntimeCommand::RunAgent(input) => {
                    let running = agent.clone();
                    let events = inner.agent_tx.clone();
                    // Synchronous hooks may wait for an approval. Keep the command loop runnable.
                    let runtime = tokio::runtime::Handle::current();
                    current = Some(tokio::task::spawn_blocking(move || {
                        let outcome = runtime.block_on(
                            std::panic::AssertUnwindSafe(
                                running.run_with_events(&input, events.clone()),
                            )
                            .catch_unwind(),
                        );
                        if outcome.is_err() {
                            let _ = events.send(AgentEvent::RunFailed {
                                error: "Run interrupted by a panic. Reopen the session.".into(),
                            });
                            let _ = events.send(AgentEvent::Done);
                        }
                    }));
                    continue;
                }
                RuntimeCommand::InterventionResponse {
                    request_id,
                    response,
                } => {
                    inner.response_router.route(&request_id, response);
                    continue;
                }
                RuntimeCommand::CancelGeneration => continue,
                RuntimeCommand::Shutdown => break,
                RuntimeCommand::LoadSkill(name) => {
                    load_skill(inner, Arc::get_mut(&mut agent).ok_or("active run")?, name).await
                }
                RuntimeCommand::RunShell(command) => {
                    if let Err(error) = run_shell(
                        inner,
                        Arc::get_mut(&mut agent).ok_or("active run")?,
                        command,
                    )
                    .await
                    {
                        sessions.notify(SessionNotice::Error(error));
                    }
                    continue;
                }
                RuntimeCommand::ListSessions => sessions.list().await,
                RuntimeCommand::SaveSession(title) => {
                    if title.as_ref().is_some_and(|name| {
                        name.trim().is_empty() || name.chars().any(char::is_control)
                    }) {
                        sessions.notify(SessionNotice::Error(
                            "Expected a nonempty, single-line title".into(),
                        ));
                        continue;
                    }
                    let confirmed = match title {
                        Some(title) => agent.rename_session(title).await,
                        None => agent.flush().await,
                    };
                    confirmed
                        .map(|()| SessionNotice::Saved(agent.session_id().as_str().into()))
                        .map_err(|error| error.to_string())
                }
                RuntimeCommand::ClearContext => {
                    let active = Arc::get_mut(&mut agent).ok_or("active run")?;
                    match active.clear_context().await {
                        Ok(()) => {
                            let snapshot = active.memory().read().map_err(|e| e.to_string())?;
                            SavedTools::read(inner, &snapshot)?.install(inner)?;
                            inner.run_metrics.reset();
                            Ok(SessionNotice::Opened(active.session_id().as_str().into()))
                        }
                        Err(error) => Err(error.to_string()),
                    }
                }
                RuntimeCommand::ClearConversation
                | RuntimeCommand::OpenSession(_)
                | RuntimeCommand::ImportLegacy(_) => {
                    let next = match command {
                        RuntimeCommand::ImportLegacy(name) => {
                            // Reject path components and Windows alternate streams.
                            if name.contains(['/', '\\', ':']) || !name.ends_with(".json") {
                                sessions.notify(SessionNotice::Error(
                                    "Expected a .json file name in the session directory".into(),
                                ));
                                continue;
                            }
                            agent_oxide::persistence::import_legacy_json(
                                sessions.store.clone(),
                                sessions.directory.join(name),
                            )
                            .await
                        }
                        RuntimeCommand::OpenSession(value) => {
                            let Ok(id) = value.parse::<SessionId>() else {
                                sessions
                                    .notify(SessionNotice::Error("Expected a session UUID".into()));
                                continue;
                            };
                            if &id == agent.session_id() {
                                sessions.notify(SessionNotice::Opened(value));
                                continue;
                            }
                            Session::open(sessions.store.clone(), id).await
                        }
                        _ => {
                            Session::create_with_messages(
                                sessions.store.clone(),
                                sessions.initial.clone(),
                            )
                            .await
                        }
                    };
                    match next {
                        Err(agent_oxide::persistence::StoreError::Exists(id)) => Err(format!(
                            "Snapshot already imported. Use /resume {}",
                            id.as_str()
                        )),
                        Err(error) => Err(error.to_string()),
                        Ok(next) => {
                            let saved = match SavedTools::read(inner, next.memory()) {
                                Ok(saved) => saved,
                                Err(error) => {
                                    sessions.notify(SessionNotice::Error(error));
                                    if let Err(error) = next.close().await {
                                        sessions.notify(SessionNotice::Error(error.to_string()));
                                    }
                                    continue;
                                }
                            };
                            let active =
                                Arc::get_mut(&mut agent).ok_or("previous run still active")?;
                            let expected = next.id();

                            let transition = active.switch_session(next).await;
                            if *active.session_id() == expected {
                                saved.install(inner)?;
                                inner.run_metrics.reset();
                                sessions.notify(SessionNotice::Opened(expected.as_str().into()));
                            }
                            if let Err(error) = transition {
                                sessions.notify(SessionNotice::Error(error.to_string()));
                            }
                            continue;
                        }
                    }
                }
            };
            sessions.notify(response.unwrap_or_else(SessionNotice::Error));
        }
        Ok(())
    }
    .await;
    let stopped = drain(inner, sessions, &mut current).await;
    let owned = Arc::try_unwrap(agent).map_err(|_| "run still owns session during shutdown")?;
    let closed = owned.close().await.map_err(|error| error.to_string());
    driving.and(stopped).and(closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bound command waits so an unreleased lease fails the test.
    pub(super) async fn receive(runtime: &Runtime) -> SessionNotice {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(notice) = runtime.session_notice() {
                    return notice;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("session command timed out")
    }

    /// Extract the confirmed UUID before sending another command.
    pub(super) async fn opened(runtime: &Runtime) -> String {
        match receive(runtime).await {
            SessionNotice::Opened(id) => id,
            other => panic!("{other:?}"),
        }
    }

    /// Only trust files explicitly selected inside the configured directory.
    #[tokio::test]
    async fn legacy_import_rejects_traversal_and_does_not_duplicate_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
        let _events = runtime.spawn();
        let first = opened(&runtime).await;
        let directory = root.path().join(".loomis/threads");
        let path = directory.join("old.json");
        let source = r#"{"version":1,"saved_at":"2025-10-11","messages":[{"role":"user","content":"old input"}]}"#;
        std::fs::write(&path, source)?;
        runtime.send(RuntimeCommand::ImportLegacy("../old.json".into()));
        assert!(matches!(receive(&runtime).await, SessionNotice::Error(_)));
        runtime.send(RuntimeCommand::ImportLegacy("old.json".into()));
        let imported = opened(&runtime).await;
        assert_ne!(first, imported);
        assert_eq!(
            runtime.ui().memory.read()?.messages()[0].content,
            "old input"
        );
        runtime.send(RuntimeCommand::ImportLegacy("old.json".into()));
        assert!(matches!(receive(&runtime).await, SessionNotice::Error(_)));
        runtime.shutdown_and_wait().await?;
        assert_eq!(std::fs::read_to_string(path)?, source);
        assert_eq!(std::fs::read_dir(directory)?.count(), 3);
        Ok(())
    }

    /// Application-specific metadata can be invalid even in a structurally
    /// valid session. The current writer must survive that failed handoff.
    #[tokio::test]
    async fn malformed_saved_tasks_leave_active_session_writable()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
        let _events = runtime.spawn();
        let first = opened(&runtime).await;
        let invalid = Session::create_with_messages(
            runtime.inner.sessions.store.clone(),
            vec![agent_oxide::Message::new(Role::System, "[TODO] malformed")],
        )
        .await?;
        let next = invalid.id();
        invalid.close().await?;
        runtime.send(RuntimeCommand::OpenSession(next.as_str().into()));
        assert!(matches!(receive(&runtime).await, SessionNotice::Error(_)));
        runtime.send(RuntimeCommand::SaveSession(None));
        assert!(matches!(receive(&runtime).await,SessionNotice::Saved(id) if id==first));
        runtime.shutdown_and_wait().await?;
        Ok(())
    }

    /// Queue both commands before yielding on a single-thread runtime. The first
    /// record requires the driver to yield, so stop is set before any model I/O.
    #[tokio::test]
    async fn switching_drains_the_cancelled_run_into_its_original_session() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::build(CoreConfig::new("unused", root.path()))
            .await
            .unwrap();
        let mut events = runtime.spawn();
        let first = opened(&runtime).await;
        let ui = runtime.ui();
        runtime.inject_hint("old hint".into());
        runtime.run_agent("old input".into());
        runtime.clear_conversation();
        assert_ne!(opened(&runtime).await, first);
        assert!(ui.pending_hints.snapshot().unwrap().is_empty());
        assert!(
            !ui.memory
                .read()
                .unwrap()
                .messages()
                .iter()
                .any(|msg| msg.content == "old input")
        );
        let mut terminal = Vec::new();
        while let Ok(event) = events.try_recv() {
            if matches!(
                event,
                AgentEvent::Cancelled
                    | AgentEvent::Done
                    | AgentEvent::RunFailed { .. }
                    | AgentEvent::RunCompleted { .. }
            ) {
                terminal.push(event);
            }
        }
        assert!(matches!(
            terminal.as_slice(),
            [AgentEvent::Cancelled, AgentEvent::Done]
        ));
        runtime.send(RuntimeCommand::OpenSession(first.clone()));
        assert_eq!(opened(&runtime).await, first);
        assert_eq!(
            ui.memory.read().unwrap().messages().last().unwrap().content,
            "old input"
        );
        runtime.shutdown_and_wait().await.unwrap();
    }

    /// An action queued before a switch must stay in the source session.
    /// No network calls are needed for local skills and direct shell commands.
    #[tokio::test]
    async fn skills_and_shell_survive_switch_and_clear_preserves_history() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::build(CoreConfig::new("unused", root.path()))
            .await
            .unwrap();
        let _events = runtime.spawn();
        let first = opened(&runtime).await;
        let ui = runtime.ui();
        let skill = ui.skill_registry.list().first().unwrap().name.clone();
        for _ in 0..2 {
            runtime.send(RuntimeCommand::LoadSkill(skill.clone()));
            assert!(matches!(
                receive(&runtime).await,
                SessionNotice::SkillLoaded(_)
            ));
        }
        let hints = ui.pending_hints.clone();
        let old = ui.memory.read().unwrap();
        runtime.run_shell("echo recorded-output".into());
        runtime.clear_conversation();
        assert_ne!(opened(&runtime).await, first);
        assert!(ui.run_metrics.snapshot().run_id.is_none());
        assert!(hints.push(old.context_id(), "stale").is_err());
        assert!(ui.active_skills.read().unwrap().is_empty());
        assert!(
            !ui.memory
                .read()
                .unwrap()
                .messages()
                .iter()
                .any(|m| m.role == Role::Tool)
        );
        runtime.send(RuntimeCommand::OpenSession(first.clone()));
        assert_eq!(opened(&runtime).await, first);
        let restored = ui.memory.read().unwrap();
        assert_eq!(
            restored
                .messages()
                .iter()
                .filter(|m| m.content.starts_with(agent_oxide::skills::SKILL_MARKER))
                .count(),
            1
        );
        assert!(
            restored
                .messages()
                .iter()
                .any(|m| m.role == Role::Tool && m.content.contains("recorded-output"))
        );
        assert!(ui.active_skills.read().unwrap().contains_key(&skill));
        runtime.send(RuntimeCommand::ClearContext);
        assert_eq!(opened(&runtime).await, first);
        assert!(ui.memory.read().unwrap().is_empty());
        runtime.shutdown_and_wait().await.unwrap();
        let store = JsonlStore::new(root.path().join(".loomis/threads"));
        let history = agent_oxide::persistence::load_trajectory(&store, first.parse().unwrap())
            .await
            .unwrap();
        assert!(history.restore_memory().unwrap().is_empty());
        let shell = crate::RunSnapshot::from_events(history.events().map(|(_, event)| event));
        assert_eq!(
            (shell.user_tool_requests, shell.tool_calls, shell.attempts),
            (1, 1, 0)
        );
        assert_eq!(shell.state, crate::RunState::Succeeded);
        assert_eq!(
            history
                .events()
                .filter(|(_, e)| matches!(
                    e.kind,
                    agent_oxide::events::EventKind::ToolResult { .. }
                ))
                .count(),
            1
        );
    }

    /// Use a private workspace to verify both shutdown and a fresh driver.
    #[tokio::test]
    async fn save_switch_and_restart_by_uuid_without_snapshot_files() {
        let root = tempfile::tempdir().unwrap();
        let config = || CoreConfig::new("unused", root.path());
        let runtime = Runtime::build(config()).await.unwrap();
        let _events = runtime.spawn();
        let first = opened(&runtime).await;
        for title in [Some("first".into()), None] {
            runtime.send(RuntimeCommand::SaveSession(title));
            assert!(matches!(receive(&runtime).await, SessionNotice::Saved(id) if id == first));
        }
        runtime.send(RuntimeCommand::ClearConversation);
        let second = opened(&runtime).await;
        assert_ne!(first, second);
        runtime.send(RuntimeCommand::ListSessions);
        assert!(
            matches!(receive(&runtime).await, SessionNotice::Listed(rows)
            if rows.len() == 2 && rows.contains(&(first.clone(), Some("first".into()))))
        );
        runtime.send(RuntimeCommand::OpenSession(first.clone()));
        assert_eq!(opened(&runtime).await, first);
        runtime.shutdown_and_wait().await.unwrap();
        let directory = root.path().join(".loomis/threads");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        assert!(!root.path().join(".loomis/current").exists());
        let restarted = Runtime::build(config()).await.unwrap();
        let _events = restarted.spawn();
        let _ = opened(&restarted).await;
        restarted.send(RuntimeCommand::OpenSession(first.clone()));
        assert_eq!(opened(&restarted).await, first);
        restarted.shutdown_and_wait().await.unwrap();
        Session::open(Arc::new(JsonlStore::new(directory)), first.parse().unwrap())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod acceptance;
