//! Hook that accumulates a user profile from agent-run lifecycle events
//! and injects a `[PROFILE]` System message each LLM call.
//!
//! # Design
//!
//! The hook collects signals at two tiers:
//!
//! **Tier 1 — real-time rules** (zero token cost, synchronous):
//! - Language detection from user input (`on_run_start`)
//! - Per-tool terminal outcomes (`on_tool_finish`)
//! - Session count + timestamp (`on_run_finish`)
//!
//! **Tier 2 — LLM synthesis** (cheap flash model, every N sessions):
//! - `coding_conventions`, `preferences`, `avoidances`,
//!   `expertise_signals`, `verbosity`
//!
//! The hook proposes a versioned edit before each request. Unchanged
//! profile text retains its position and identity across session restores.
//!
//! # Synthesis
//!
//! Every `SYNTHESIS_INTERVAL` sessions, the hook collects the most
//! recent user/assistant messages from conversation memory, sends them
//! to the flash model with a structured prompt, and merges the parsed
//! results into the profile. The engine awaits synthesis before Done.

mod synthesis;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agent_oxide::engine::{AgentHook, RunOutcome, ToolOutcome};
use agent_oxide::memory::SharedMemory;
use agent_oxide::provider::ToolCall;

use crate::profile::{PROFILE_MARKER, ProfileStore, build_profile_system_message, has_cjk};

// ── Constants ────────────────────────────────────────────────────────────────

/// How many agent runs between LLM-driven profile synthesis passes.
///
/// Set conservatively — synthesis blocks the agent loop briefly and
/// consumes a few hundred tokens.  Five sessions is frequent enough
/// to pick up on preferences quickly without wasting API calls.
const SYNTHESIS_INTERVAL: u64 = 5;

/// Agent hook that collects user behaviour signals, periodically
/// synthesises them via LLM, and injects a `[PROFILE]` System message
/// so the agent personalises its responses.
pub struct ProfileHook {
    /// Shared profile store — loaded at construction, saved after each run.
    store: Arc<RwLock<ProfileStore>>,
    /// The cheap model used for synthesis (e.g. `"deepseek-chat"`).
    flash_model: String,
}

impl ProfileHook {
    /// Create a new profile hook.
    ///
    /// Loads (or creates) the profile from
    /// `<workspace_root>/.loomis/profile.json`.
    pub fn new(workspace_root: PathBuf, flash_model: String) -> Self {
        let store = Arc::new(RwLock::new(ProfileStore::load(&workspace_root)));
        Self { store, flash_model }
    }
}

#[agent_oxide::async_trait]
impl AgentHook for ProfileHook {
    fn name(&self) -> &'static str {
        "profile"
    }

    /// Detect the user's language from their first few messages.
    ///
    /// Uses a crude CJK heuristic (Unicode block range check) that
    /// is cheap, synchronous, and correct for Chinese users.
    /// Once set to `"zh-CN"`, the preference is sticky — subsequent
    /// English-only messages won't flip it back.  The LLM synthesis
    /// may refine this later.
    async fn on_run_start(
        &self,
        _session_id: &str,
        user_input: &str,
        _memory: &SharedMemory,
        _ctx: &mut agent_oxide::HookContext<'_>,
    ) {
        let Ok(mut store) = self.store.write() else {
            tracing::error!("Cannot update profile: store lock poisoned");
            return;
        };

        // Sticky: once we've detected Chinese, don't regress.
        if store.profile.language_preference != "zh-CN" && has_cjk(user_input) {
            store.profile.language_preference = "zh-CN".to_string();
        }
    }

    /// Persist the updated profile and optionally trigger synthesis.
    ///
    /// Synthesis fires when `total_sessions - last_synthesis_session`
    /// reaches `SYNTHESIS_INTERVAL`.
    async fn on_run_finish(
        &self,
        _session_id: &str,
        _outcome: &RunOutcome,
        memory: &SharedMemory,
        ctx: &mut agent_oxide::HookContext<'_>,
    ) {
        let needs_synthesis = {
            let Ok(mut store) = self.store.write() else {
                tracing::error!("Cannot update profile: store lock poisoned");
                return;
            };

            // A hand-edited profile can contain stale or out-of-range counters.
            store.profile.total_sessions = store.profile.total_sessions.saturating_add(1);
            store.profile.updated_at = agent_oxide::util::iso8601_now();
            store.save();

            store
                .profile
                .total_sessions
                .saturating_sub(store.profile.last_synthesis_session)
                >= SYNTHESIS_INTERVAL
        };

        if needs_synthesis {
            self.run_synthesis(memory, ctx).await;
        }
    }

    /// Record each completed request once without storing its payload.
    /// Only hooks that approved a call receive its terminal outcome.
    fn on_tool_finish(&self, _: &str, tool_call: &ToolCall, outcome: ToolOutcome<'_>) {
        let Ok(mut store) = self.store.write() else {
            tracing::error!("Cannot record tool outcome: profile store lock poisoned");
            return;
        };
        let stats = store
            .profile
            .tool_stats
            .entry(tool_call.function.name.clone())
            .or_default();
        stats.total_calls = stats.total_calls.saturating_add(1);
        match outcome {
            ToolOutcome::Success(_) => stats.successes = stats.successes.saturating_add(1),
            ToolOutcome::Failed(_) => stats.failures = stats.failures.saturating_add(1),
            ToolOutcome::Aborted(_) => stats.aborted = stats.aborted.saturating_add(1),
            // Keep the existing derived rejection counter for older profiles.
            ToolOutcome::Rejected(_) => {}
        }
    }

    /// Refresh the `[PROFILE]` System message.
    ///
    /// Refresh the profile after all previous tool results are confirmed.
    /// A new block follows the static prompt to preserve the cache prefix.
    async fn before_llm_call(
        &self,
        _session_id: &str,
        mem: &agent_oxide::Memory,
        _ctx: &mut agent_oxide::HookContext<'_>,
    ) -> Result<Option<agent_oxide::memory::ContextPatch>, agent_oxide::AgentError> {
        let store = self
            .store
            .read()
            .map_err(|_| agent_oxide::AgentError::Memory("profile lock poisoned".into()))?;
        Ok(mem.system_patch(
            "profile",
            PROFILE_MARKER,
            vec![build_profile_system_message(&store.profile)],
        )?)
    }
}
