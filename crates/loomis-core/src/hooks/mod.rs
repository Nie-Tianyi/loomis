//! Concrete [`AgentHook`](agent_oxide::engine::AgentHook) implementations.

mod plan_mode_hook;
mod profile_hook;
mod system_prompt_hook;
mod todo_hook;

// Re-export the shared System-message placement helper from `agent_oxide::util`.
pub use agent_oxide::util::insert_before_history;

pub use agent_oxide::observability::ObservabilityHook;
pub use agent_oxide::sandbox::SandboxHook;
pub use plan_mode_hook::{PlanModeHook, PlanModeState};
pub use profile_hook::ProfileHook;
// Framework-provided skill hook (agent_oxide::skills) — re-exported so
// frontends keep consuming it through loomis-core.
pub use agent_oxide::skills::SkillHook;
pub(crate) use system_prompt_hook::SYSPROMPT_MARKER;
pub use system_prompt_hook::SystemPromptHook;
pub use todo_hook::TodoListHook;
