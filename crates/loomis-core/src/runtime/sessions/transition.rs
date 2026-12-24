//! Validate saved tool state before replacing the active writer. Store errors
//! are recoverable notices. A failed install after a committed handoff must
//! stop the driver because the shared tools would describe the wrong context.

use super::{RuntimeInner, SessionAgent, SessionId, SessionNotice, TodoItem};
use agent_oxide::{memory::Memory, provider::Role};
use std::sync::atomic::Ordering;

/// Parse saved prompts before handing off the current session. A malformed
/// saved todo block must leave the old session and its UI state usable.
struct SavedTools {
    /// Restored task list.
    todos: Vec<TodoItem>,
    /// Activated skills keyed by their saved name.
    active: std::collections::HashMap<String, String>,
    /// Whether the workspace is in read-only planning mode.
    plan: bool,
}

impl SavedTools {
    /// Restore named skills and task state from the saved system messages.
    fn read(snapshot: &Memory) -> Result<Self, String> {
        let mut todos = Vec::new();
        let mut active = std::collections::HashMap::new();
        let mut plan = false;
        for msg in snapshot
            .messages()
            .iter()
            .filter(|m| m.role == Role::System)
        {
            let Some(text) = msg.content.as_text() else {
                continue;
            };
            plan |= text.starts_with(crate::hooks::PLAN_MODE_MARKER);
            if let Some(json) = text.strip_prefix(crate::tools::TODO_MARKER) {
                todos = serde_json::from_str(json.trim())
                    .map_err(|e| format!("Invalid saved todo list: {e}"))?;
            }
            if let Some((name, content)) = agent_oxide::skills::SkillHook::saved_skill(msg) {
                active.insert(name, content.to_owned());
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

/// Restore the active snapshot before displaying the startup banner or a clear.
pub(super) fn restore(inner: &RuntimeInner, agent: &SessionAgent) -> Result<(), String> {
    let snapshot = agent
        .memory()
        .read()
        .map_err(|error| format!("read session {}: {error}", agent.session_id().as_str()))?;
    SavedTools::read(&snapshot)?.install(inner)
}

/// Clear only after the writer confirms the edit, preserving the session ID.
pub(super) async fn clear(inner: &RuntimeInner, agent: &mut SessionAgent) -> Result<(), String> {
    if let Err(error) = agent.clear_context().await {
        inner
            .sessions
            .notify(SessionNotice::Error(error.to_string()));
        return Ok(());
    }
    restore(inner, agent)?;
    publish_transition(inner, agent.session_id())
}

/// Open a saved session or create a fresh one. Requests for the current ID
/// acknowledge it without competing for the exclusive writer.
pub(super) async fn switch(
    inner: &RuntimeInner,
    agent: &mut SessionAgent,
    requested: Option<String>,
) -> Result<(), String> {
    let sessions = &inner.sessions;
    let target = if let Some(value) = requested {
        let Ok(id) = value.parse::<SessionId>() else {
            sessions.notify(SessionNotice::Error("Expected a session UUID".into()));
            return Ok(());
        };
        if &id == agent.session_id() {
            sessions.notify(SessionNotice::Opened(value));
            return Ok(());
        }
        Some(id)
    } else {
        None
    };
    let next = match sessions.open(target).await {
        Ok(next) => next,
        Err(error) => {
            sessions.notify(SessionNotice::Error(error.to_string()));
            return Ok(());
        }
    };
    let saved = match SavedTools::read(next.memory()) {
        Ok(saved) => saved,
        Err(error) => {
            sessions.notify(SessionNotice::Error(error));
            if let Err(error) = next.close().await {
                sessions.notify(SessionNotice::Error(format!(
                    "close rejected session: {error}"
                )));
            }
            return Ok(());
        }
    };

    // Closing the previous writer may fail after the replacement is live.
    // The active ID determines which context the frontend must display.
    let expected = next.id();
    let transition = agent.switch_session(next).await;
    if *agent.session_id() == expected {
        saved.install(inner)?;
        publish_transition(inner, &expected)?;
    }
    if let Err(error) = transition {
        sessions.notify(SessionNotice::Error(error.to_string()));
    }
    Ok(())
}

/// Discard old shell output and metrics before the UI reads its new snapshot.
fn publish_transition(inner: &RuntimeInner, id: &SessionId) -> Result<(), String> {
    inner
        .sessions
        .shell_context
        .clear()
        .map_err(|error| error.to_string())?;
    inner.run_metrics.reset();
    inner
        .sessions
        .notify(SessionNotice::Opened(id.as_str().into()));
    Ok(())
}
