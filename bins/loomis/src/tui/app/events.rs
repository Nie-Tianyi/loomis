//! Apply runtime events in delivery order. Settle partial output before
//! starting a new step or displaying a terminal outcome.

use super::{App, ChatMessage, Instant};
use crate::tui::messages::{AssistantStatus, ToolCallState};
use loomis_core::{AgentEvent, CallOrigin};

impl App {
    /// Commit the current output once and clear its pending state.
    fn settle_output(&mut self, outcome: AssistantStatus) {
        let Some(start) = self.pending_output.take() else {
            return;
        };
        for message in self.messages.iter_mut().skip(start) {
            match message {
                ChatMessage::Assistant { status, .. } if *status == AssistantStatus::Streaming => {
                    *status = outcome;
                }
                ChatMessage::ToolCall {
                    origin: CallOrigin::Llm,
                    state,
                    ..
                } if outcome == AssistantStatus::Interrupted
                    && matches!(state, ToolCallState::Running) =>
                {
                    *state = ToolCallState::Error("Interrupted before execution".into());
                }
                _ => {}
            }
        }
    }

    /// Streams an [`AgentEvent`] into the display state.
    ///
    /// This is called from the main event loop via `try_recv` — it processes
    /// events faster than the render frame rate, so the display stays current.
    pub fn apply_event(&mut self, event: AgentEvent) {
        match event {
            // ── Run lifecycle ────────────────────────────────────────
            AgentEvent::RunStarted { .. } => {
                self.settle_output(AssistantStatus::Interrupted);
                self.streaming = true;
                self.finishing = false;
                self.run_started_at = Some(Instant::now());
            }

            AgentEvent::RunCompleted { .. } => {
                self.settle_output(AssistantStatus::Completed);
                self.finishing = true;
                self.run_started_at = None;
            }

            AgentEvent::RunFailed { error } => {
                self.settle_output(AssistantStatus::Interrupted);
                self.finishing = true;
                self.selection = None;
                self.run_started_at = None;
                let content = format!(
                    "{}\n\nPress Ctrl+R to retry the last submission.",
                    improve_error_message(&error)
                );
                self.messages.push(ChatMessage::Error {
                    content,
                    timestamp: ChatMessage::now_timestamp(),
                });
            }

            AgentEvent::Cancelled => {
                self.settle_output(AssistantStatus::Interrupted);
                self.finishing = false;
                self.selection = None;
                self.run_started_at = None;
                self.messages.push(ChatMessage::System {
                    content: "[Cancelled]".into(),
                    timestamp: ChatMessage::now_timestamp(),
                });
            }

            // ── LLM output ───────────────────────────────────────────
            AgentEvent::Token(text) if text.is_empty() => {}
            AgentEvent::Token(text) => match self.messages.last_mut() {
                Some(ChatMessage::Assistant {
                    content,
                    status: AssistantStatus::Streaming,
                    ..
                }) => {
                    content.push_str(&text);
                }
                _ => {
                    self.pending_output.get_or_insert(self.messages.len());
                    self.messages.push(ChatMessage::Assistant {
                        status: AssistantStatus::Streaming,
                        content: text,
                        timestamp: ChatMessage::now_timestamp(),
                    });
                }
            },

            AgentEvent::ReasoningToken(text) => match self.messages.last_mut() {
                Some(ChatMessage::Reasoning { content, .. }) => {
                    content.push_str(&text);
                }
                _ => {
                    self.messages.push(ChatMessage::Reasoning {
                        content: text,
                        timestamp: ChatMessage::now_timestamp(),
                    });
                }
            },

            // ── Tool lifecycle ───────────────────────────────────────
            AgentEvent::ToolCallStart { id, name } => {
                self.pending_output.get_or_insert(self.messages.len());
                self.selection = None;
                self.messages.push(ChatMessage::ToolCall {
                    id,
                    name,
                    args: String::new(),
                    state: ToolCallState::Running,
                    origin: CallOrigin::Llm,
                    progress_lines: Vec::new(),
                    timestamp: ChatMessage::now_timestamp(),
                });
            }

            AgentEvent::ToolCall {
                id,
                name,
                arguments,
                origin,
            } => {
                if origin == CallOrigin::Llm {
                    self.settle_output(AssistantStatus::Completed);
                }
                // Upsert: if ToolCallStart already created a Running entry
                // for this id, update its args; otherwise create one.
                let existing = self.messages.iter_mut().rev().find(|msg| {
                    matches!(msg, ChatMessage::ToolCall { id: mid, state: ToolCallState::Running, .. } if *mid == id)
                });
                match existing {
                    Some(ChatMessage::ToolCall { args, .. }) => {
                        *args = arguments;
                    }
                    _ => {
                        self.messages.push(ChatMessage::ToolCall {
                            id,
                            name,
                            args: arguments,
                            state: ToolCallState::Running,
                            origin,
                            progress_lines: Vec::new(),
                            timestamp: ChatMessage::now_timestamp(),
                        });
                    }
                }
            }

            AgentEvent::ToolSuccessful { id, output, .. } => {
                for msg in self.messages.iter_mut().rev() {
                    if let ChatMessage::ToolCall { id: mid, state, .. } = msg
                        && *mid == id
                    {
                        *state = ToolCallState::Complete(output);
                        break;
                    }
                }
            }

            AgentEvent::ToolRejected {
                id,
                name: _,
                reason,
            } => {
                for msg in self.messages.iter_mut().rev() {
                    if let ChatMessage::ToolCall { id: mid, state, .. } = msg
                        && *mid == id
                    {
                        *state = ToolCallState::Rejected(reason);
                        break;
                    }
                }
            }

            AgentEvent::ToolFailure { id, name: _, error } => {
                for msg in self.messages.iter_mut().rev() {
                    if let ChatMessage::ToolCall { id: mid, state, .. } = msg
                        && *mid == id
                    {
                        *state = ToolCallState::Error(error);
                        break;
                    }
                }
            }

            AgentEvent::ToolProgress { id, message, .. } => {
                for msg in self.messages.iter_mut().rev() {
                    if let ChatMessage::ToolCall {
                        id: mid,
                        state,
                        progress_lines,
                        ..
                    } = msg
                        && *mid == id
                        && matches!(state, ToolCallState::Running)
                    {
                        progress_lines.push(message);
                        break;
                    }
                }
            }

            // ── Intervention ─────────────────────────────────────────
            AgentEvent::InterventionRequired(req) => {
                self.selection = None;
                self.messages.push(ChatMessage::Intervene {
                    request_id: req.request_id,
                    title: req.title,
                    description: req.description,
                    options: req.options,
                    responded: false,
                    chosen: None,
                    custom_text: None,
                    timestamp: ChatMessage::now_timestamp(),
                });
                // Default-select the first option so it renders highlighted
                // immediately, before the user presses any key.
                self.intervene_selection = Some(0);
            }

            // ── Terminal sentinel ────────────────────────────────────
            AgentEvent::Done => {
                self.finishing = false;
                self.streaming = false;
                self.run_started_at = None;
            }
        }

        // Auto-scroll to bottom when new content arrives and user hasn't
        // manually scrolled up.
        if self.auto_scroll {
            self.scroll_offset = 0;
        }
    }
}

/// Appends an actionable hint to common error categories so the user
/// knows what to do next (Nielsen #9: help users recognize, diagnose,
/// and recover from errors). Unknown errors pass through unchanged.
pub(super) fn improve_error_message(error: &str) -> String {
    match error {
        "response filtered by provider" | "invalid stream finish reason: ContentFilter" => {
            return "The provider filtered the response. Try rephrasing your request.".into();
        }
        "provider error: insufficient system resources"
        | "invalid stream finish reason: InsufficientSystemResource" => {
            return "The provider has insufficient resources. Please retry later.".into();
        }
        "invalid finish reason: Length" | "invalid stream finish reason: Length" => {
            return "The tool request was truncated. No tools in this batch were executed.".into();
        }
        _ if error.starts_with("invalid tool call at index ")
            || matches!(
                error,
                "invalid finish reason: ToolCalls" | "invalid stream finish reason: ToolCalls"
            ) =>
        {
            return format!(
                "The model produced an invalid tool call. No tools in this batch were executed.\n{error}"
            );
        }
        "response missing finish_reason" | "stream ended before receiving finish_reason" => {
            return "The response ended unexpectedly. Any output above may be incomplete.".into();
        }
        "response has no choices" | "model returned empty output" => {
            return "The model returned no answer.".into();
        }
        _ if error.starts_with("invalid stream finish reason:")
            || error.starts_with("invalid finish reason:") =>
        {
            return format!("The model did not complete the response.\n{error}");
        }
        _ => {}
    }
    let lower = error.to_lowercase();
    let hint = if lower.contains("api key")
        || lower.contains("apikey")
        || lower.contains("unauthorized")
        || lower.contains("401")
    {
        Some("Check that DEEPSEEK_API is set correctly in your environment or .env file.")
    } else if lower.contains("rate limit") || lower.contains("429") {
        Some("Rate limited — wait a moment before retrying.")
    } else if lower.contains("timeout") || lower.contains("timed out") {
        Some("The request timed out — check your network connection and try again.")
    } else if lower.contains("connect") || lower.contains("dns") || lower.contains("network") {
        Some("Network error — check your connection and proxy settings.")
    } else {
        None
    };

    match hint {
        Some(h) => format!("{error}\nHint: {h}"),
        None => error.to_string(),
    }
}
