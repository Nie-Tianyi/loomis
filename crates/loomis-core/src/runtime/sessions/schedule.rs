//! Serialize ownership of the running agent. Replies and metadata requests
//! stay live during a run. Idle edits retain arrival order across cancellation.

use super::{AgentEvent, RuntimeCommand, RuntimeInner, SessionAgent};
use futures_util::FutureExt;
use std::{collections::VecDeque, sync::Arc};
use tokio::{sync::mpsc, task::JoinHandle};

/// Work held by the driver while an engine task borrows the current session.
#[derive(Default)]
pub(super) struct Schedule {
    /// The only task allowed to run the agent.
    current: Option<JoinHandle<()>>,
    /// Commands that must finish on the original session before a handoff.
    pending: VecDeque<RuntimeCommand>,
}

impl Schedule {
    /// Return the next runnable command. A failed join terminates the driver.
    /// A handoff first stops the active task, then follows all deferred edits.
    pub(super) async fn next(
        &mut self,
        inner: &RuntimeInner,
        commands: &mut mpsc::UnboundedReceiver<RuntimeCommand>,
    ) -> Result<Option<RuntimeCommand>, String> {
        loop {
            let Some(task) = self.current.as_mut() else {
                if let Some(command) = self.pending.pop_front() {
                    return Ok(Some(command));
                }
                return Ok(commands.recv().await);
            };
            let incoming = tokio::select! {
                result = task => {
                    self.current = None;
                    result.map_err(|error| format!("run interrupted: {error}"))?;
                    continue;
                }
                incoming = commands.recv() => incoming,
            };
            // An exhaustive match forces new commands to define their run policy.
            let Some(command) = incoming else {
                return Ok(None);
            };
            match command {
                RuntimeCommand::RunShell(_) | RuntimeCommand::LoadSkill(_) => {
                    self.pending.push_back(command)
                }
                RuntimeCommand::InterventionResponse { .. }
                | RuntimeCommand::ListSessions
                | RuntimeCommand::SaveSession(_) => return Ok(Some(command)),
                RuntimeCommand::RunAgent(_)
                | RuntimeCommand::ClearContext
                | RuntimeCommand::ClearConversation
                | RuntimeCommand::OpenSession(_)
                | RuntimeCommand::CancelGeneration
                | RuntimeCommand::Shutdown => {
                    self.drain(inner).await?;
                    self.pending.push_back(command);
                }
            }
        }
    }

    /// Start an idle run. Only a panic requires synthetic terminal events.
    pub(super) fn start(
        &mut self,
        inner: &RuntimeInner,
        running: Arc<SessionAgent>,
        input: crate::MessageContent,
    ) {
        let events = inner.agent_tx.clone();
        self.current = Some(tokio::spawn(async move {
            let outcome =
                std::panic::AssertUnwindSafe(running.run_with_events(input, events.clone()))
                    .catch_unwind()
                    .await;
            if outcome.is_err() {
                if events
                    .send(AgentEvent::RunFailed {
                        error: "Run interrupted by a panic. Reopen the session.".into(),
                    })
                    .is_err()
                {
                    return;
                }
                if events.send(AgentEvent::Done).is_err() {
                    tracing::debug!("run receiver closed");
                }
            }
        }));
    }

    /// Release approval waiters before joining. Restore routing even on join
    /// failure so no waiter can leak into the next session.
    pub(super) async fn drain(&mut self, inner: &RuntimeInner) -> Result<(), String> {
        if let Some(task) = self.current.take() {
            inner.sessions.stop.send_replace(true);
            inner.response_router.suspend();
            let outcome = task.await;
            inner.response_router.resume();
            inner.sessions.stop.send_replace(false);
            outcome.map_err(|error| format!("run interrupted: {error}"))?;
        }
        Ok(())
    }
}
