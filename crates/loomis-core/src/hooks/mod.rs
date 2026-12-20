//! Concrete [`AgentHook`](agent_oxide::engine::AgentHook) implementations.

mod compact;
pub(crate) use compact::{SUMMARY_INSTRUCTIONS, micro_compact};
mod plan_mode_hook;
mod profile_hook;
mod shell_context;
pub(crate) use shell_context::ShellContextHook;
mod system_prompt_hook;
mod todo_hook;

pub use agent_oxide::sandbox::SandboxHook;
pub use plan_mode_hook::{PlanModeHook, PlanModeState};
pub use profile_hook::ProfileHook;
// Framework-provided skill hook (agent_oxide::skills) — re-exported so
// frontends keep consuming it through loomis-core.
pub use agent_oxide::skills::SkillHook;
pub(crate) use plan_mode_hook::PLAN_MODE_MARKER;
pub use system_prompt_hook::SystemPromptHook;
pub use todo_hook::TodoListHook;

/// Apply one validated proposal to a detached test snapshot.
#[cfg(test)]
async fn edit(hook: &impl agent_oxide::AgentHook, memory: &mut agent_oxide::Memory) {
    if let Some(patch) = hook
        .before_llm_call(
            memory.context_id().as_str(),
            memory,
            &mut agent_oxide::HookContext::default(),
        )
        .await
        .unwrap()
    {
        *memory = memory.patched(&patch).unwrap();
    }
}
