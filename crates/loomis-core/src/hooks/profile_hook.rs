//! Save tool and run counters before periodic synthesis. Cancellation leaves
//! the run recorded and the previous checkpoint eligible for retry.

mod synthesis;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::{RwLock, RwLockWriteGuard};

use agent_oxide::engine::{AgentHook, RunOutcome, ToolOutcome};
use agent_oxide::memory::{ContextPatch, SharedMemory};
use agent_oxide::provider::ToolCall;
use agent_oxide::{AgentError, HookContext, Memory};

use crate::profile::{
    PROFILE_MARKER, ProfileStore, UserProfile, build_profile_system_message, has_cjk,
};

/// Completed runs required since the last successful synthesis.
const SYNTHESIS_INTERVAL: u64 = 5;

/// Collect workspace signals and inject a versioned profile system message.
pub struct ProfileHook {
    /// Serialize mutations and disk writes to preserve their order.
    store: RwLock<ProfileStore>,
    /// Model selected for periodic preference extraction.
    flash_model: String,
}

impl ProfileHook {
    /// Load the workspace profile or use defaults for missing or invalid data.
    pub fn new(workspace_root: PathBuf, flash_model: String) -> Self {
        Self {
            store: RwLock::new(ProfileStore::load(&workspace_root)),
            flash_model,
        }
    }

    /// Skip best-effort updates after a panic poisons the store.
    fn write_store(&self) -> Option<RwLockWriteGuard<'_, ProfileStore>> {
        self.store
            .write()
            .map_err(|_| {
                tracing::error!("Cannot update profile: store lock poisoned");
            })
            .ok()
    }

    /// Count all terminal outcomes. Copy the profile only when synthesis
    /// is due so the caller can release the lock before model I/O.
    fn finish_run(&self) -> Option<UserProfile> {
        let mut store = self.write_store()?;
        store.profile.total_sessions = store.profile.total_sessions.saturating_add(1);
        store.save_changes();

        // A hand-edited checkpoint may be ahead of the run counter.
        let profile = &store.profile;
        let elapsed_runs = profile
            .total_sessions
            .saturating_sub(profile.last_synthesis_session);
        (elapsed_runs >= SYNTHESIS_INTERVAL).then(|| profile.clone())
    }

    /// Merge evidence into live counters only if the request still covers
    /// the latest completed run. Ignore responses overtaken by another run.
    fn commit_synthesis(&self, session_count: u64, update: synthesis::SynthesisUpdate) {
        let Some(mut store) = self.write_store() else {
            return;
        };
        if store.profile.total_sessions != session_count {
            return;
        }
        update.merge(&mut store.profile);
        store.profile.last_synthesis_session = session_count;
        store.save_changes();
    }
}

#[agent_oxide::async_trait]
impl AgentHook for ProfileHook {
    /// Stable identifier for diagnostics and context edits.
    fn name(&self) -> &'static str {
        "profile"
    }

    /// English-only input preserves a previously detected Chinese preference.
    async fn on_run_start(
        &self,
        _session_id: &str,
        user_input: &str,
        _memory: &SharedMemory,
        _ctx: &mut HookContext<'_>,
    ) {
        if has_cjk(user_input)
            && let Some(mut store) = self.write_store()
            && store.profile.language_preference != "zh-CN"
        {
            store.profile.language_preference = "zh-CN".into();
        }
    }

    /// Save the run first. Failed or cancelled synthesis retries on the next run.
    async fn on_run_finish(
        &self,
        _session_id: &str,
        _outcome: &RunOutcome,
        memory: &SharedMemory,
        ctx: &mut HookContext<'_>,
    ) {
        let Some(snapshot) = self.finish_run() else {
            return;
        };
        if let Some(update) = synthesis::generate(&self.flash_model, &snapshot, memory, ctx).await {
            self.commit_synthesis(snapshot.total_sessions, update);
        }
    }

    /// Record each completed request once without storing its payload.
    /// Only hooks that approved a call receive its terminal outcome.
    fn on_tool_finish(&self, _: &str, tool_call: &ToolCall, outcome: ToolOutcome<'_>) {
        let Some(mut store) = self.write_store() else {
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

    /// Propose an edit only when the rendered profile changes. Propagate
    /// lock and patch errors to the engine before dispatch.
    async fn before_llm_call(
        &self,
        _session_id: &str,
        memory: &Memory,
        _ctx: &mut HookContext<'_>,
    ) -> Result<Option<ContextPatch>, AgentError> {
        let message = {
            let store = self
                .store
                .read()
                .map_err(|_| AgentError::Memory("profile lock poisoned".into()))?;
            build_profile_system_message(&store.profile)
        };
        Ok(memory.system_patch(self.name(), PROFILE_MARKER, vec![message])?)
    }
}
