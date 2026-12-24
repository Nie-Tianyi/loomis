//! JSONL session driver. Commands are ordered on the driver channel, while
//! approvals await replies without occupying a worker. The engine alone
//! publishes normal terminal events. Session replies never impersonate a run.

#[cfg(test)]
mod acceptance;
mod actions;
mod schedule;
#[cfg(test)]
mod tests;
mod title;
mod transition;

use super::*;
use agent_oxide::{
    events::SessionId,
    jsonl::JsonlStore,
    persistence::{Session, SessionQuery, SessionStore},
};
use schedule::Schedule;
use std::num::NonZeroUsize;
use tokio::sync::watch;

/// The engine instance whose exclusive writer belongs to this driver.
type SessionAgent = Agent<crate::app::ConversationClient>;

/// Asynchronous reply consumed by the frontend after draining engine events.
#[derive(Debug)]
pub enum SessionNotice {
    /// An active session is available. Rebuild the display from its memory.
    Opened(String),
    /// Display a definition warning or failure once after the first open.
    StartupDiagnostic(String),
    /// Writer confirmed a barrier or name change.
    Saved(String),
    /// The skill instructions are confirmed in the active context.
    SkillLoaded(String),
    /// Stable UUIDs and optional display titles for the picker.
    Listed(Vec<(String, Option<String>)>),
    /// No successful transition should be displayed.
    Error(String),
}

/// Workspace store, cancellation signal and frontend notice channel.
pub(crate) struct Sessions {
    /// Display-only notices from initial skill and subagent discovery.
    pub(crate) startup_diagnostics: Vec<String>,
    /// Fresh workspace instructions for /new, independent of startup restore.
    pub(crate) initial: Vec<agent_oxide::Message>,
    /// Optional observer registered only on the parent agent.
    auto_title: Option<Arc<title::AutoTitle>>,
    /// Session namespace selected by configuration.
    store: Arc<JsonlStore>,
    /// Set before waiting for the old run, reset only after it drains.
    pub(crate) stop: watch::Sender<bool>,
    /// Approved local output waiting for the next model request.
    pub(crate) shell_context: crate::hooks::ShellContextHook,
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
            auto_title: None,
            store: Arc::new(JsonlStore::new(directory)),
            initial: Vec::new(),
            startup_diagnostics: Vec::new(),
            stop: watch::channel(false).0,
            shell_context: Default::default(),
            replies,
            notices: Mutex::new(notices),
        }
    }

    /// Acquire one writer for startup or handoff. A fresh session always
    /// uses the workspace seed, even when startup resumed an older thread.
    pub(crate) async fn open(
        &self,
        id: Option<SessionId>,
    ) -> Result<Session, agent_oxide::persistence::StoreError> {
        match id {
            Some(id) => Session::open(self.store.clone(), id).await,
            None => Session::create_with_messages(self.store.clone(), self.initial.clone()).await,
        }
    }

    /// Share the same client and model configuration as the main agent's Flash hooks.
    pub(crate) fn configure_titles(
        &mut self,
        client: DeepSeekClient,
        model: &str,
    ) -> Arc<dyn agent_oxide::events::EventObserver> {
        let observer = Arc::new(title::AutoTitle::new(client, model.to_owned()));
        self.auto_title = Some(observer.clone());
        observer
    }

    /// A creation-only log is eligible even if reopened before its first turn.
    /// Cleared conversations retain their history and must not be retitled.
    async fn pending_title(&self, id: &SessionId) -> title::PendingTitle {
        if let Some(observer) = &self.auto_title {
            match self.store.metadata(id.clone()).await {
                Ok(meta) if meta.title.is_none() && meta.last_sequence.0.get() == 1 => {
                    return observer.listen(id.clone());
                }
                Ok(_) => {}
                Err(_) => tracing::warn!(session = id.as_str(), "Cannot check title eligibility"),
            }
        }
        Box::pin(std::future::pending())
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

    /// Present exactly one outcome for a fallible frontend request.
    fn reply(&self, result: Result<SessionNotice, String>) {
        self.notify(result.unwrap_or_else(SessionNotice::Error));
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

/// Confirm prior writes, optionally renaming the session. Reject invalid
/// metadata before sending any edit to the writer.
async fn save(agent: &SessionAgent, title: Option<String>) -> Result<SessionNotice, String> {
    let result = match title {
        Some(title) => {
            if title.trim().is_empty() || title.chars().any(char::is_control) {
                return Err("Expected a nonempty, single-line title".into());
            }
            agent.rename_session(title).await
        }
        None => agent.flush().await,
    };
    result
        .map(|()| SessionNotice::Saved(agent.session_id().as_str().into()))
        .map_err(|error| error.to_string())
}

/// Keep cleanup outside the command loop so early errors still release the writer.
pub(super) async fn drive(
    inner: &RuntimeInner,
    agent: SessionAgent,
    commands: mpsc::UnboundedReceiver<RuntimeCommand>,
) -> Result<(), String> {
    let mut agent = Arc::new(agent);
    let mut schedule = Schedule::default();
    let driving = process_commands(inner, &mut agent, &mut schedule, commands).await;
    let stopped = schedule.drain(inner).await;
    let owned = Arc::try_unwrap(agent).map_err(|_| "run still owns session during shutdown")?;
    let closed = owned.close().await.map_err(|error| error.to_string());
    driving.and(stopped).and(closed)
}

/// Route only runnable commands. Recoverable errors stay on the notice
/// channel. Ownership and post-commit failures propagate to shutdown.
async fn process_commands(
    inner: &RuntimeInner,
    agent: &mut Arc<SessionAgent>,
    schedule: &mut Schedule,
    mut commands: mpsc::UnboundedReceiver<RuntimeCommand>,
) -> Result<(), String> {
    let sessions = &inner.sessions;
    transition::restore(inner, agent)?;
    sessions.notify(SessionNotice::Opened(agent.session_id().as_str().into()));
    // Opening rebuilds the transcript. Deliver warnings afterwards and
    // outside the command loop so later session switches never repeat them.
    for message in &sessions.startup_diagnostics {
        sessions.notify(SessionNotice::StartupDiagnostic(message.clone()));
    }
    let mut pending_title = sessions.pending_title(agent.session_id()).await;
    loop {
        // Keep the same scheduler future alive if the title wins. Dropping a drain
        // midway could abandon an active run with the approval router suspended.
        let command = {
            let next = schedule.next(inner, &mut commands);
            tokio::pin!(next);
            tokio::select! {
                command = &mut next => command?,
                generated = &mut pending_title => {
                    pending_title = Box::pin(std::future::pending());
                    if let Some(title) = generated
                        && let Err(error) = save(agent, Some(title)).await
                    {
                        sessions.notify(SessionNotice::Error(error));
                    }
                    next.await?
                }
            }
        };
        let Some(command) = command else { break };
        let previous = agent.session_id().clone();
        match command {
            RuntimeCommand::RunAgent(input) => schedule.start(inner, agent.clone(), input),
            RuntimeCommand::InterventionResponse {
                request_id,
                response,
            } => {
                inner.response_router.route(&request_id, response);
            }
            // Schedule has already drained the run before yielding cancellation.
            RuntimeCommand::CancelGeneration => {}
            RuntimeCommand::Shutdown => break,
            RuntimeCommand::LoadSkill(name) => {
                sessions.reply(actions::load_skill(inner, idle(agent)?, name).await)
            }
            RuntimeCommand::RunShell(command) => {
                if let Err(error) = actions::run_shell(inner, command).await {
                    sessions.notify(SessionNotice::Error(error));
                }
            }
            RuntimeCommand::ListSessions => sessions.reply(sessions.list().await),
            RuntimeCommand::SaveSession(title) => {
                let rename = title.is_some();
                let result = save(agent, title).await;
                if rename && result.is_ok() {
                    pending_title = Box::pin(std::future::pending());
                }
                sessions.reply(result);
            }
            RuntimeCommand::ClearContext => transition::clear(inner, idle(agent)?).await?,
            RuntimeCommand::ClearConversation => {
                transition::switch(inner, idle(agent)?, None).await?
            }
            RuntimeCommand::OpenSession(id) => {
                transition::switch(inner, idle(agent)?, Some(id)).await?
            }
        }
        if agent.session_id() != &previous {
            pending_title = sessions.pending_title(agent.session_id()).await;
        }
    }
    Ok(())
}

/// Require exclusive access for edits once the scheduler has joined the run.
fn idle(agent: &mut Arc<SessionAgent>) -> Result<&mut SessionAgent, String> {
    Arc::get_mut(agent).ok_or_else(|| "previous run still owns session".into())
}
