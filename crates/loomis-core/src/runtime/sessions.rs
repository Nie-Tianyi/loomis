//! Opt-in JSONL driver. Commands are ordered on the driver channel, while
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
    /// Stable UUIDs and optional display titles for the picker.
    Listed(Vec<(String, Option<String>)>),
    /// No successful transition should be displayed.
    Error(String),
}

/// Controls shared with the context during explicit integration runs.
pub(crate) struct Sessions {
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
            store: Arc::new(JsonlStore::new(directory)),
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
    fn notify(&self, notice: SessionNotice) {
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
                threads.push((metadata.id.as_str().to_owned(), metadata.title));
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

/// Own the agent and ensure the final close is awaited even after a driver error.
pub(super) async fn drive(
    inner: &RuntimeInner,
    sessions: &Sessions,
    agent: Agent<DeepSeekClient>,
    mut commands: mpsc::UnboundedReceiver<RuntimeCommand>,
) -> Result<(), String> {
    let initial = agent
        .memory()
        .read()
        .map_err(|_| "initial memory poisoned")?
        .to_context_vec();
    let mut agent = Arc::new(agent);
    let mut current = None;
    sessions.notify(SessionNotice::Opened(agent.session_id().as_str().into()));
    let driving: Result<(), String> = async {
        while let Some(command) = commands.recv().await {
            if matches!(
                command,
                RuntimeCommand::Shutdown
                    | RuntimeCommand::CancelGeneration
                    | RuntimeCommand::ClearConversation
                    | RuntimeCommand::OpenSession(_)
                    | RuntimeCommand::RunAgent(_)
            ) {
                drain(inner, sessions, &mut current).await?;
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
                RuntimeCommand::RunShell(_) => {
                    Err("Direct shell commands are unavailable in JSONL integration mode.".into())
                }
                RuntimeCommand::ListSessions => sessions.list().await,
                RuntimeCommand::SaveSession(title) => {
                    let confirmed = match title {
                        Some(title) => agent.rename_session(title).await,
                        None => agent.flush().await,
                    };
                    confirmed
                        .map(|()| SessionNotice::Saved(agent.session_id().as_str().into()))
                        .map_err(|error| error.to_string())
                }
                RuntimeCommand::ClearConversation | RuntimeCommand::OpenSession(_) => {
                    let next = match command {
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
                            Session::create_with_messages(sessions.store.clone(), initial.clone())
                                .await
                        }
                    };
                    match next {
                        Err(error) => Err(error.to_string()),
                        Ok(next) => {
                            let active =
                                Arc::get_mut(&mut agent).ok_or("previous run still active")?;
                            let expected = next.id();
                            let transition = active.switch_session(next).await;
                            if *active.session_id() == expected {
                                inner.trace_store.reset_metrics();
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
    async fn receive(runtime: &Runtime) -> SessionNotice {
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
    async fn opened(runtime: &Runtime) -> String {
        match receive(runtime).await {
            SessionNotice::Opened(id) => id,
            other => panic!("{other:?}"),
        }
    }

    /// Queue both commands before yielding on a single-thread runtime. The first
    /// record requires the driver to yield, so stop is set before any model I/O.
    #[tokio::test]
    async fn switching_drains_the_cancelled_run_into_its_original_session() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::build(CoreConfig::new("unused", root.path()).jsonl(true))
            .await
            .unwrap();
        let mut events = runtime.spawn();
        let first = opened(&runtime).await;
        let ui = runtime.ui();
        runtime.inject_hint("old hint".into());
        runtime.run_agent("old input".into());
        runtime.clear_conversation();
        assert_ne!(opened(&runtime).await, first);
        assert!(ui.pending_hints.lock().unwrap().is_empty());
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

    /// Use a private workspace to verify both shutdown and a fresh driver.
    #[tokio::test]
    async fn save_switch_and_restart_by_uuid_without_snapshot_files() {
        let root = tempfile::tempdir().unwrap();
        let config = || CoreConfig::new("unused", root.path()).jsonl(true);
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
