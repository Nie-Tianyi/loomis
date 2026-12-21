//! [`AskUserQuestionTool`] — lets the LLM ask the user a question.
//!
//! # How it works
//!
//! The tool pauses the agent and shows an interactive prompt in the frontend
//! via the existing [`InterventionRequired`](agent_oxide::engine::AgentEvent::InterventionRequired)
//! mechanism.  The user navigates options (or types free-form text) and
//! their response is returned as the tool output.
//!
//! # Comparison with SandboxHook
//!
//! | Aspect | SandboxHook | AskUserQuestionTool |
//! |--------|-------------|---------------------|
//! | Trigger point | `before_tool_call` hook | `execute_stream` (during tool exec) |
//! | Who initiates | Shell tool call by LLM | LLM calls this tool directly |
//! | Purpose | Security approval | Information gathering |
//! | Options | Fixed (Approve/Deny/Other) | LLM-defined |
//! | Timeout | 2 minutes | 5 minutes |

use std::time::Duration;

use agent_oxide::InterventionOption;
use agent_oxide::tools::{ProgressStream, ToolError, tool};
use schemars::JsonSchema;
use serde::Deserialize;

use agent_oxide::engine::intervention::InterventionError;

// ── Args ────────────────────────────────────────────────────────────────────

/// Arguments for the ask_user_question tool.
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AskUserQuestionArgs {
    /// The question or prompt to show the user. Displayed prominently.
    #[schemars(
        description = "The question or prompt to show the user. Be clear and specific about what you need them to answer."
    )]
    pub question: String,

    /// Optional additional context, explanation, or background for the
    /// question. Shown below the question in a dimmer style.
    #[schemars(
        description = "Optional additional context, explanation, or background for the question."
    )]
    pub description: Option<String>,

    /// Fixed choices. Omit them for a free-form question.
    pub options: Option<Vec<String>>,
    /// Optional label for an additional free-form response alongside fixed choices.
    pub text_input_label: Option<String>,
}

/// Build fixed choices and an optional text field without interpreting labels.
fn question_options(
    choices: Option<Vec<String>>,
    text_label: Option<String>,
) -> Vec<InterventionOption> {
    let mut options: Vec<_> = choices
        .unwrap_or_default()
        .into_iter()
        .map(InterventionOption::Choice)
        .collect();
    if let Some(label) = text_label {
        options.push(InterventionOption::TextInput(label));
    } else if options.is_empty() {
        options.push(InterventionOption::TextInput("Answer…".into()));
    }
    options
}

// ── Tool ────────────────────────────────────────────────────────────────────

/// Lets the LLM ask the user a question and wait for their response.
///
/// Use this when you need the user to make a choice, provide input, or
/// answer a question that only they can answer — preferences, design
/// decisions, clarification of ambiguous requirements, confirmation of
/// actions, information only the user knows, etc.
///
/// # Parameters
///
/// ```json
/// {
///   "question": "Which approach should I use?",
///   "description": "Option A is faster, Option B is more maintainable.",
///   "options": ["Option A", "Option B"],
///   "text_input_label": "Other…"
/// }
/// ```
///
/// # Response
///
/// - Predefined option selected → the label text (e.g. `"Option A"`)
/// - Free-form option → the custom text only
/// - User cancelled (Esc) → error
/// - Timeout after 5 minutes → error
#[tool(
    name = "ask_user_question",
    description = "Ask the user a question and wait for their response. Use this when you \
         need the user to make a choice, provide input, or answer a question that only \
         they can answer.\n\n\
         You can provide predefined options for the user to choose from, or leave \
         options empty for a free-form text response.\n\n\
         When to use:\n\
         - Asking for user preferences or design decisions\n\
         - Requesting clarification on ambiguous requirements\n\
         - Confirming potentially destructive actions\n\
         - Gathering information only the user knows\n\n\
         When NOT to use:\n\
         - Asking questions you can answer from the codebase or tools\n\
         - Asking rhetorical questions\n\
         - Asking for information that doesn't affect your next action",
    args = AskUserQuestionArgs
)]
pub struct AskUserQuestionTool;

impl AskUserQuestionTool {
    /// Create a lazy stream so the engine can await the UI without holding a thread.
    fn execute_stream(
        &self,
        args: AskUserQuestionArgs,
        ctx: &agent_oxide::ToolContext,
    ) -> Result<ProgressStream, ToolError> {
        Ok(super::intervention_stream(Self::ask(args, ctx.clone())))
    }

    /// Await one reply and return the label or text. Dismissal, timeout and
    /// disconnection fail only this call and let the model decide how to proceed.
    async fn ask(
        args: AskUserQuestionArgs,
        ctx: agent_oxide::ToolContext,
    ) -> Result<String, ToolError> {
        let options = question_options(args.options, args.text_input_label);
        let response = ctx
            .request_intervention(
                args.question,
                args.description.unwrap_or_default(),
                options.clone(),
                Duration::from_secs(300),
            )
            .await;

        let response = match response {
            Ok(resp) => resp,
            Err(InterventionError::Timeout) => {
                tracing::error!("Timed out waiting for user response");
                return Err(ToolError::Execution(
                    "Timed out waiting for user response (5 minutes)".into(),
                ));
            }
            Err(InterventionError::Disconnected) => {
                tracing::error!("Intervention channel disconnected (TUI may have exited)");
                return Err(ToolError::Execution(
                    "Intervention channel disconnected (TUI may have exited)".into(),
                ));
            }
        };

        // Build output from the user's response.
        match (response.chosen, response.custom_text) {
            (None, _) => Err(ToolError::Execution("User cancelled the question".into())),
            (Some(_), Some(custom)) => {
                // User selected a text-input option and typed custom text.
                Ok(custom)
            }
            (Some(idx), None) => {
                // User selected a specific option.
                let label = options
                    .get(idx)
                    .map(|option| option.label().to_owned())
                    .unwrap_or_else(|| format!("Option {idx}"));
                Ok(label)
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::tools::Tool;

    /// Punctuation cannot turn a choice into a prompt or suppress a text field.
    #[test]
    fn question_types_are_independent_of_labels() {
        assert_eq!(
            question_options(Some(vec!["Wait…".into()]), Some("Explain".into())),
            [
                InterventionOption::Choice("Wait…".into()),
                InterventionOption::TextInput("Explain".into())
            ]
        );
        assert!(matches!(
            question_options(None, None).as_slice(),
            [InterventionOption::TextInput(_)]
        ));
    }

    #[test]
    fn test_name() {
        assert_eq!(AskUserQuestionTool.name(), "ask_user_question");
    }

    #[test]
    fn test_description() {
        assert!(AskUserQuestionTool.description().contains("Ask the user"));
    }

    #[test]
    fn test_parameters_schema() {
        let params = AskUserQuestionTool.parameter_schema();
        assert_eq!(params["type"], "object");
        assert!(
            params["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("question"))
        );
        assert_eq!(params["additionalProperties"], false);
    }

    #[test]
    fn test_invalid_json() {
        let tool = AskUserQuestionTool;
        let err = Tool::execute_stream(&tool, "garbage", &agent_oxide::ToolContext::default())
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_missing_question_field() {
        let tool = AskUserQuestionTool;
        let err = Tool::execute_stream(
            &tool,
            r#"{"wrong": "field"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_extra_field_rejected() {
        let tool = AskUserQuestionTool;
        let err = Tool::execute_stream(
            &tool,
            r#"{"question": "hello", "extra": true}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }
}
