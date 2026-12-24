//! Build bounded profile requests from snapshots. Only a complete response
//! advances the checkpoint. Cancellation and invalid output leave it retryable.

use super::ProfileHook;
use crate::profile::{UserProfile, Verbosity, truncate};
use agent_oxide::{
    memory::SharedMemory,
    provider::{CompletionRequest, FinishReason, Message, Role},
};

/// How many recent user + assistant messages to include as context
/// for the synthesis prompt.
const SYNTHESIS_CONTEXT_SIZE: usize = 10;

/// Maximum bytes per message included in the synthesis prompt.
/// Longer messages are truncated to keep the prompt compact.
const SYNTHESIS_MSG_MAX_BYTES: usize = 1000;

impl ProfileHook {
    /// Snapshot the two sources independently and release their guards
    /// before constructing the request. Errors never include conversation text.
    fn synthesis_request(&self, memory: &SharedMemory) -> Result<CompletionRequest, &'static str> {
        let profile_json = {
            let store = self.store.read().map_err(|_| "profile lock poisoned")?;
            serde_json::to_string_pretty(&store.profile)
                .map_err(|_| "profile serialization failed")?
        };
        let snapshot = memory.read().map_err(|_| "memory unavailable")?;
        let recent = snapshot
            .messages()
            .iter()
            .rev()
            .filter(|message| matches!(message.role, Role::User | Role::Assistant))
            .take(SYNTHESIS_CONTEXT_SIZE)
            .map(|message| {
                format!(
                    "[{}]: {}",
                    message.role.label(),
                    truncate(&message.content.text_preview(), SYNTHESIS_MSG_MAX_BYTES)
                )
            })
            .collect::<Vec<_>>();
        let prompt = build_synthesis_prompt(&profile_json, &recent.join("\n\n"));
        Ok(CompletionRequest::new(
            &self.flash_model,
            vec![Message::new(Role::User, prompt)],
        ))
    }

    /// Await the configured model without locks. Provider failures, incomplete
    /// generations and cancelled calls leave the existing preferences intact.
    pub(super) async fn run_synthesis(
        &self,
        memory: &SharedMemory,
        ctx: &mut agent_oxide::HookContext<'_>,
    ) {
        let request = match self.synthesis_request(memory) {
            Ok(request) => request,
            Err(reason) => {
                tracing::warn!(reason, "Cannot prepare profile synthesis");
                return;
            }
        };
        let Ok(response) = ctx.generate(request).await else {
            tracing::warn!("Profile synthesis failed. Retrying on the next run");
            return;
        };
        let Some(choice) = response.choices.into_iter().next() else {
            tracing::warn!("Profile synthesis returned no choices");
            return;
        };
        if choice.finish_reason != Some(FinishReason::Stop)
            || choice
                .message
                .tool_calls
                .is_some_and(|calls| !calls.is_empty())
        {
            tracing::warn!("Discarding incomplete profile synthesis");
            return;
        }
        let Some(update) = choice
            .message
            .content
            .as_deref()
            .and_then(parse_synthesis_response)
        else {
            tracing::warn!("Discarding invalid profile synthesis");
            return;
        };
        let Ok(mut store) = self.store.write() else {
            tracing::error!("Cannot commit synthesis: profile lock poisoned");
            return;
        };
        update.merge(&mut store.profile);
        store.profile.last_synthesis_session = store.profile.total_sessions;
        store.profile.updated_at = agent_oxide::util::iso8601_now();
        store.save();
    }
}

/// Build the structured prompt sent to the flash model for profile synthesis.
///
/// The prompt asks the model to extract user behaviour signals from
/// recent conversation context and return a JSON object.  We
/// explicitly instruct the model to be conservative — only signals
/// clearly supported by evidence should be added.
fn build_synthesis_prompt(profile_json: &str, context_text: &str) -> String {
    format!(
        "\
You are analysing a user's interaction patterns with an AI coding assistant.

## Current profile

```json
{profile_json}
```

## Recent conversation context

{context_text}

## Task

Based EXCLUSIVELY on the conversation context above, update the
following profile fields.  Be conservative — only add signals clearly
supported by concrete evidence in the conversation.  Merge new
insights with existing values — do NOT discard valid previous
observations unless the conversation explicitly contradicts them.

Return ONLY valid JSON (no markdown, no preamble) with these fields:

- \"preferences\": array of strings — what the user clearly prefers
  (e.g. \"先解释再写代码\", \"functional patterns\")
- \"avoidances\": array of strings — things the user clearly avoids
  or dislikes (e.g. \"过度抽象\", \"unsafe code\")
- \"expertise_signals\": array of strings — demonstrable skill level
  indicators (e.g. \"Rust 中级\", \"TypeScript 新手\")
- \"coding_conventions\": array of strings — observed coding style
  (e.g. \"snake_case\", \"中文注释\", \"2-space indent\")
- \"verbosity\": one of \"concise\", \"normal\", \"detailed\" —
  inferred from whether the user asks for more or less detail
- \"language_preference\": \"zh-CN\" or \"en-US\"

If there is no new evidence for a field, return an empty array (or
the current verbosity / language_preference value unchanged).  Do NOT
invent signals."
    )
}

/// Partial evidence from a single completed model response.
#[derive(Debug, serde::Deserialize, Default)]
#[serde(default)]
struct SynthesisUpdate {
    /// Preferred interaction patterns.
    preferences: Vec<String>,
    /// Behaviors the user wants to avoid.
    avoidances: Vec<String>,
    /// Demonstrated areas of expertise.
    expertise_signals: Vec<String>,
    /// Observed project conventions.
    coding_conventions: Vec<String>,
    /// Missing verbosity leaves the existing setting unchanged.
    verbosity: Option<Verbosity>,
    /// An empty language carries no evidence.
    language_preference: String,
}

impl SynthesisUpdate {
    /// Apply only supported preferences. Preserve counters and timestamps
    /// owned by lifecycle hooks and leave omitted fields unchanged.
    fn merge(self, profile: &mut UserProfile) {
        for (target, evidence) in [
            (&mut profile.preferences, self.preferences),
            (&mut profile.avoidances, self.avoidances),
            (&mut profile.expertise_signals, self.expertise_signals),
            (&mut profile.coding_conventions, self.coding_conventions),
        ] {
            if !evidence.is_empty() {
                *target = evidence;
            }
        }
        if let Some(verbosity) = self.verbosity {
            profile.verbosity = verbosity;
        }
        if !self.language_preference.trim().is_empty() {
            profile.language_preference = self.language_preference;
        }
    }
}

/// Extract a [`SynthesisUpdate`] from the raw LLM response text.
///
/// Handles three common LLM output patterns:
/// 1. Pure JSON (`{"preferences": [...]}`)
/// 2. JSON inside a markdown code fence (` ```json ... ``` `)
/// 3. JSON with trailing text (finds the outermost `{…}`)
///
/// Returns `None` when no valid JSON object can be located.
fn parse_synthesis_response(text: &str) -> Option<SynthesisUpdate> {
    let json_str = extract_json_object(text)?;

    // Deserializer errors can quote arbitrary values from the response.
    serde_json::from_str(json_str).ok()
}

/// Locate a JSON object (`{…}`) in arbitrary text, preferring the
/// content inside a ` ```json ` code fence when present.
fn extract_json_object(text: &str) -> Option<&str> {
    // Pattern 1: ```json … ``` block
    if let Some(start) = text.find("```json") {
        let after_fence = &text[start + 7..];
        if let Some(end) = after_fence.find("```") {
            return Some(after_fence[..end].trim());
        }
    }

    // Pattern 2: bare { … }
    let open = text.find('{')?;
    let close = text.rfind('}')?;
    if close > open {
        Some(&text[open..=close])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_parse_clean_json() -> Result<(), &'static str> {
        let json = r#"{"preferences":["likes rust"],"avoidances":[],"expertise_signals":[],"coding_conventions":[],"verbosity":"concise","language_preference":"en-US"}"#;
        let update = parse_synthesis_response(json).ok_or("invalid fixture")?;
        assert_eq!(update.preferences, vec!["likes rust"]);
        assert!(update.avoidances.is_empty());
        assert_eq!(update.verbosity, Some(Verbosity::Concise));
        assert_eq!(update.language_preference, "en-US");
        Ok(())
    }

    #[test]
    fn test_parse_json_in_code_block() -> Result<(), &'static str> {
        let text = "Some preamble text\n```json\n{\"preferences\":[\"prefers async\"],\"avoidances\":[],\"expertise_signals\":[],\"coding_conventions\":[],\"verbosity\":\"normal\",\"language_preference\":\"\"}\n```\nMore text";
        let update = parse_synthesis_response(text).ok_or("invalid fixture")?;
        assert_eq!(update.preferences, vec!["prefers async"]);
        Ok(())
    }

    #[test]
    fn test_parse_bare_json_with_surrounding_text() -> Result<(), &'static str> {
        let text = "Here's the profile: {\"preferences\":[\"test\"],\"avoidances\":[],\"expertise_signals\":[],\"coding_conventions\":[],\"verbosity\":\"detailed\",\"language_preference\":\"\"} done.";
        let update = parse_synthesis_response(text).ok_or("invalid fixture")?;
        assert_eq!(update.preferences, vec!["test"]);
        assert_eq!(update.verbosity, Some(Verbosity::Detailed));
        Ok(())
    }

    #[test]
    fn test_parse_malformed_returns_none() {
        assert!(parse_synthesis_response("not json at all").is_none());
        assert!(parse_synthesis_response("").is_none());
    }

    /// The model may update one preference without returning other fields.
    #[test]
    fn partial_update_preserves_detail_level_and_existing_evidence() -> Result<(), &'static str> {
        let mut profile = UserProfile {
            verbosity: Verbosity::Detailed,
            avoidances: vec!["noise".into()],
            ..Default::default()
        };
        let update = parse_synthesis_response(r#"{"preferences":["one"],"avoidances":[]}"#)
            .ok_or("invalid fixture")?;
        update.merge(&mut profile);
        assert_eq!(profile.preferences, ["one"]);
        assert_eq!(profile.avoidances, ["noise"]);
        assert_eq!(profile.verbosity, Verbosity::Detailed);
        Ok(())
    }
}
