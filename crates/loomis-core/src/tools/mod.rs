//! Concrete tool implementations.
//!
//! Shared utilities for concrete tools live here.

mod ask_user_question;
mod calculator;
mod edit;
mod enter_plan_mode;
mod exit_plan_mode;
mod glob;
mod grep;
mod ls;
mod read;
mod shell;
mod todo;
mod write;

pub use ask_user_question::AskUserQuestionTool;
pub use calculator::CalculatorTool;
pub use edit::EditTool;
pub use enter_plan_mode::EnterPlanModeTool;
pub use exit_plan_mode::ExitPlanModeTool;
pub(crate) use exit_plan_mode::archive_plan;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use ls::LsTool;
pub use read::ReadTool;
pub use shell::ShellTool;
// Framework-provided skill tool (agent_oxide::skills) — re-exported so
// frontends keep consuming it through loomis-core.
pub use agent_oxide::skills::SkillTool;
pub use todo::{TODO_MARKER, TodoItem, TodoTool};
pub use write::WriteTool;

// ── Shared helpers ─────────────────────────────────────────────────────────

/// Drive a question inside its progress stream. Dropping the stream cancels
/// the pending intervention. A completed wait always emits one terminal event.
fn intervention_stream(
    response: impl Future<Output = Result<String, agent_oxide::ToolError>> + Send + 'static,
) -> agent_oxide::ProgressStream {
    use agent_oxide::{Progress, ProgressStream};
    ProgressStream::new(Box::pin(futures_util::stream::once(async move {
        match response.await {
            Ok(output) => Progress::Done(output),
            Err(error) => Progress::Failed(error.to_string()),
        }
    })))
}

/// Build a single-line content preview for progress display.
///
/// Shows the first non-empty line, truncated to 80 characters.
/// Appends a line-count hint for multi-line content.
pub(crate) fn content_preview(content: &str, prefix: &str) -> String {
    if content.is_empty() {
        return String::new();
    }

    let first_line = content.lines().next().unwrap_or("");
    let line_count = content.lines().count();

    let truncated = if first_line.len() > 80 {
        let boundary = first_line.floor_char_boundary(77);
        format!("{}...", &first_line[..boundary])
    } else {
        first_line.to_string()
    };

    if line_count > 1 {
        format!("{prefix}: {} (+{} more lines)", truncated, line_count - 1)
    } else {
        format!("{prefix}: {}", truncated)
    }
}

#[cfg(test)]
mod intervention_tests {
    use super::{AskUserQuestionTool, ExitPlanModeTool};
    use crate::hooks::PlanModeState;
    use agent_oxide::{
        AgentEvent, InterventionResponse, Progress, ResponseRouter, Tool, ToolContext,
    };
    use futures_util::StreamExt;
    use std::sync::{Arc, atomic::Ordering};

    /// Poll one request and answer it on the same Tokio worker. A tool that
    /// closes early, emits extra events or loses its reply fails the test.
    async fn answer(
        tool: &dyn Tool,
        args: &str,
        chosen: Option<usize>,
        custom_text: Option<&str>,
    ) -> Result<Progress, Box<dyn std::error::Error>> {
        let router = Arc::new(ResponseRouter::new());
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let context = ToolContext::new(router.clone(), Some(sender));
        let mut stream = tool.execute_stream(args, &context)?;
        assert!(futures_util::poll!(stream.next()).is_pending());
        let AgentEvent::InterventionRequired(request) = events.try_recv()? else {
            return Err("expected a user prompt".into());
        };
        let response = InterventionResponse {
            chosen,
            custom_text: custom_text.map(str::to_owned),
        };
        assert!(router.route(&request.request_id, response));
        let terminal = stream.next().await.ok_or("missing terminal event")?;
        assert!(stream.next().await.is_none());
        Ok(terminal)
    }

    /// Choices and free text reach the model. Dismissal fails only this call.
    #[tokio::test]
    async fn question_returns_selected_text_or_failure() -> Result<(), Box<dyn std::error::Error>> {
        let args = r#"{"question":"Which?","options":["blue"],"text_input_label":"Other"}"#;
        let tool = AskUserQuestionTool;
        assert!(
            matches!(answer(&tool, args, Some(0), None).await?, Progress::Done(text) if text == "blue")
        );
        assert!(
            matches!(answer(&tool, args, Some(1), Some("green")).await?, Progress::Done(text) if text == "green")
        );
        assert!(matches!(
            answer(&tool, args, None, None).await?,
            Progress::Failed(_)
        ));
        Ok(())
    }

    /// Only explicit approval may deactivate plan mode and archive the snapshot.
    #[tokio::test]
    async fn plan_review_preserves_state_until_approval() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = tempfile::tempdir()?;
        let source = workspace.path().join("plan.md");
        let archive = workspace.path().join("plans");
        let state = Arc::new(PlanModeState::default());
        state.active.store(true, Ordering::SeqCst);
        let tool = ExitPlanModeTool::new(state.clone(), source.clone(), archive.clone());
        assert!(tool.execute_stream("{}", &ToolContext::default()).is_err());
        std::fs::write(&source, "# Review")?;
        assert!(
            matches!(answer(&tool, "{}", Some(1), Some("revise")).await?, Progress::Done(text) if text.contains("revise"))
        );
        assert!(matches!(
            answer(&tool, "{}", Some(2), None).await?,
            Progress::Failed(_)
        ));
        assert!(state.active.load(Ordering::SeqCst));
        assert!(!archive.exists());
        assert!(matches!(
            answer(&tool, "{}", Some(0), None).await?,
            Progress::Done(_)
        ));
        assert!(!state.active.load(Ordering::SeqCst));
        let saved = std::fs::read_dir(archive)?
            .next()
            .ok_or("missing archive")??;
        assert_eq!(std::fs::read_to_string(saved.path())?, "# Review");
        Ok(())
    }
}
