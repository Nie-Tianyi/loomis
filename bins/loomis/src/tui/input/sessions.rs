//! Request session changes through the runtime. Rebuild the transcript only
//! after the driver confirms a switch, without replaying tool calls.
use super::{App, ChatMessage, KeyCode, KeyEvent, RuntimeCommand};
use crate::tui::messages::{AssistantStatus, ThreadPicker, ThreadRow, truncate_for_display};
use loomis_core::Role;
impl App {
    /// Handles keyboard input while the thread picker overlay is active.
    ///
    /// Only `Esc`, `Enter`, `Up`, and `Down` are processed; all other keys
    /// are swallowed to prevent input from leaking into the chat.
    pub(super) fn handle_thread_picker_key(&mut self, key: KeyEvent) -> Option<RuntimeCommand> {
        let picker = self.thread_picker.as_mut()?;

        match key.code {
            KeyCode::Esc => {
                self.thread_picker = None;
                None
            }
            KeyCode::Enter => {
                let id = picker.threads.get(picker.selected)?.id.clone();
                self.thread_picker = None;
                Some(RuntimeCommand::OpenSession(id))
            }
            KeyCode::Up => {
                if picker.selected > 0 {
                    picker.selected -= 1;
                }
                None
            }
            KeyCode::Down => {
                if picker.selected + 1 < picker.threads.len() {
                    picker.selected += 1;
                }
                None
            }
            _ => None, // swallow all other keys
        }
    }
    /// Apply only confirmed asynchronous session operations to the UI.
    pub(in crate::tui) fn apply_session_notice(&mut self, notice: loomis_core::SessionNotice) {
        use loomis_core::SessionNotice;
        let timestamp = ChatMessage::now_timestamp();
        match notice {
            SessionNotice::Opened(id) => {
                self.thread_picker = None;
                self.intervene_selection = None;
                if self.intervene_text_mode {
                    self.input = std::mem::take(&mut self.intervene_saved_input);
                    self.input_cursor = self.intervene_saved_cursor;
                    self.intervene_text_mode = false;
                }
                self.selection = None;
                self.pending_shell_confirm = None;
                // Only the initial open can reuse the startup banner. Later
                // switches need their session confirmation even when empty.
                let startup_banner = if self.conversation_title.is_none()
                    && matches!(self.messages.as_slice(), [ChatMessage::Welcome { .. }])
                {
                    self.messages.pop()
                } else {
                    None
                };
                self.conversation_title = Some(id.clone());
                self.last_submitted_input = None;
                self.rebuild_messages_from_memory();
                // System prompts are hidden. A resumed transcript with visible
                // history takes precedence over the display-only banner.
                if self.messages.is_empty()
                    && let Some(banner) = startup_banner
                {
                    self.messages.push(banner);
                    return;
                }
                self.messages.insert(
                    0,
                    ChatMessage::System {
                        content: format!("JSONL session {id}"),
                        timestamp,
                    },
                );
            }
            SessionNotice::StartupDiagnostic(content) => self
                .messages
                .push(ChatMessage::System { content, timestamp }),
            SessionNotice::SkillLoaded(name) => self.messages.push(ChatMessage::System {
                content: format!("Loaded skill {name}."),
                timestamp,
            }),
            SessionNotice::Saved(id) => self.messages.push(ChatMessage::System {
                content: format!("Session {id} saved."),
                timestamp,
            }),
            SessionNotice::Error(content) => self
                .messages
                .push(ChatMessage::Error { content, timestamp }),
            SessionNotice::Listed(rows) => {
                if rows.is_empty() {
                    self.messages.push(ChatMessage::System {
                        content: "No saved sessions.".into(),
                        timestamp,
                    })
                } else {
                    self.thread_picker = Some(ThreadPicker {
                        threads: rows
                            .into_iter()
                            .map(|(id, title)| ThreadRow { id, title })
                            .collect(),
                        selected: 0,
                    })
                }
            }
        }
    }

    /// Rebuilds `self.messages` (TUI display) from the current state of
    /// `self.memory`. Used after `/resume` to restore display history.
    fn rebuild_messages_from_memory(&mut self) {
        self.pending_output = None;
        self.messages.clear();
        self.auto_scroll = true;
        self.scroll_offset = 0;
        // Release the snapshot guard before allocating presentation state.
        let msgs = match self.memory.read() {
            Ok(memory) => memory.messages().to_vec(),
            Err(_) => {
                self.messages.push(ChatMessage::Error {
                    content: "Cannot restore conversation display: memory lock poisoned.".into(),
                    timestamp: ChatMessage::now_timestamp(),
                });
                return;
            }
        };

        let ts = ChatMessage::now_timestamp();

        for msg in &msgs {
            match msg.role {
                Role::System => {
                    // System messages in memory are LLM context (system prompt,
                    // environment info, project rules) — skip them so they
                    // don't clutter the chat display after /resume.
                }
                Role::User => {
                    self.messages.push(ChatMessage::User {
                        content: msg.content.text_preview().into_owned(),
                        timestamp: ts.clone(),
                    });
                }
                Role::Assistant => {
                    // Append compact tool-call summary if present
                    let content = if let Some(ref tool_calls) = msg.tool_calls {
                        let tc_list: Vec<String> = tool_calls
                            .iter()
                            .map(|tc| format!("[Tool: {} (id: {})]", tc.function.name, tc.id))
                            .collect();
                        if msg.content.text_preview().is_empty() {
                            tc_list.join("\n")
                        } else {
                            format!("{}\n\n{}", msg.content.text_preview(), tc_list.join("\n"))
                        }
                    } else {
                        msg.content.text_preview().into_owned()
                    };
                    self.messages.push(ChatMessage::Assistant {
                        status: AssistantStatus::Completed,
                        content,
                        timestamp: ts.clone(),
                    });
                }
                Role::Tool => {
                    let preview = truncate_for_display(&msg.content.text_preview(), 500);
                    let id = msg.tool_call_id.as_deref().unwrap_or("?");
                    self.messages.push(ChatMessage::System {
                        content: format!("[Tool result: {id}]\n{preview}"),
                        timestamp: ts.clone(),
                    });
                }
                _ => {}
            }
        }
    }
}
