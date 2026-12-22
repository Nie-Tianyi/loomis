//! Apply idle skill edits and local shell work without starting a model run.
//! A failed edit leaves the shared skill selection unchanged.

use super::{AgentEvent, CommandVerdict, RuntimeInner, SessionAgent, SessionNotice};
use crate::user_shell::execute_shell_command;
use std::sync::{Arc, RwLock};

/// Apply the skill immediately through the same patch as the model's SkillTool.
pub(super) async fn load_skill(
    inner: &RuntimeInner,
    agent: &mut SessionAgent,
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
        .before_llm_call(
            agent.session_id().as_str(),
            &snapshot,
            &mut agent_oxide::HookContext::default(),
        )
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
pub(super) async fn run_shell(inner: &RuntimeInner, command: String) -> Result<(), String> {
    if let CommandVerdict::Blocked { reason } = inner.shell_filter.classify(&command) {
        return Err(reason);
    }
    // These events only update the UI. No model tool is looked up or dispatched.
    let id = format!("shell-{}", agent_oxide::events::MessageId::fresh());
    let name = String::from("shell");
    publish(
        inner,
        AgentEvent::ToolCall {
            id: id.clone(),
            name: name.clone(),
            arguments: serde_json::json!({"command":command}).to_string(),
            origin: crate::CallOrigin::User,
        },
    );
    let runner = inner.shell_runner.clone();
    let input = command.clone();
    let result = tokio::task::spawn_blocking(move || execute_shell_command(&runner, &input))
        .await
        .unwrap_or_else(|error| Err(format!("Shell task interrupted: {error}")));
    let queued = inner.sessions.shell_context.record(&command, &result);
    publish(
        inner,
        match result {
            Ok(output) => AgentEvent::ToolSuccessful { id, name, output },
            Err(error) => AgentEvent::ToolFailure { id, name, error },
        },
    );
    queued.map_err(|error| error.to_string())
}

/// A disconnected display must not discard output reserved for the next prompt.
fn publish(inner: &RuntimeInner, event: AgentEvent) {
    if inner.agent_tx.send(event).is_err() {
        tracing::debug!("shell display receiver closed");
    }
}
