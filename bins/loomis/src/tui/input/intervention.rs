//! Route approval choices and free-form answers while preserving the draft.
use super::{App, ChatMessage, KeyCode, KeyEvent, RuntimeCommand};
use loomis_core::InterventionResponse;
impl App {
    /// Returns `true` if there is an unresponded [`ChatMessage::Intervene`]
    /// in the message list.
    pub(crate) fn has_pending_intervene(&self) -> bool {
        self.messages.iter().rev().any(|msg| {
            matches!(
                msg,
                ChatMessage::Intervene {
                    responded: false,
                    ..
                }
            )
        })
    }

    /// Routes all key presses while an intervention prompt is active.
    ///
    /// Two sub-modes:
    /// - **Navigation** (`intervene_text_mode == false`): ↑↓ to move
    ///   highlight, Enter to select, Esc to cancel, first-char to jump.
    /// - **Text input** (`intervene_text_mode == true`): typing custom
    ///   text for a text-input option. Enter submits, Esc goes back.
    pub(super) fn handle_intervene_key(&mut self, key: KeyEvent) -> Option<RuntimeCommand> {
        // ── Text-input sub-mode ──────────────────────────────────
        if self.intervene_text_mode {
            return self.handle_intervene_text_key(key);
        }

        // ── Navigation sub-mode ──────────────────────────────────
        // Lazy-init the selection to the first option.
        let options_len = self.intervene_options().len();
        if self
            .intervene_selection
            .is_none_or(|index| index >= options_len)
        {
            self.intervene_selection = Some(0);
        }

        match key.code {
            KeyCode::Up => {
                if let Some(sel) = self.intervene_selection.as_mut() {
                    *sel = sel.saturating_sub(1);
                }
                None
            }
            KeyCode::Down => {
                if let Some(sel) = self.intervene_selection.as_mut() {
                    *sel = (*sel + 1).min(options_len.saturating_sub(1));
                }
                None
            }
            KeyCode::Enter => {
                let sel = self.intervene_selection.unwrap_or(0);
                if matches!(
                    self.intervene_options().get(sel),
                    Some(loomis_core::InterventionOption::TextInput(_))
                ) {
                    self.enter_intervene_text_mode();
                    None
                } else {
                    // Regular option — confirm immediately.
                    self.complete_intervene(Some(sel), None)
                }
            }
            KeyCode::Esc => {
                // Cancel the intervention.
                self.complete_intervene(None, None)
            }
            KeyCode::Char(c) => {
                // Navigate to the first option whose label starts with
                // this character (case-insensitive). Does NOT auto-confirm.
                let c_lower = c.to_ascii_lowercase();
                if let Some(index) = self
                    .intervene_options()
                    .iter()
                    .position(|opt| opt.label().to_ascii_lowercase().starts_with(c_lower))
                {
                    self.intervene_selection = Some(index);
                }
                None
            }
            _ => None,
        }
    }

    /// Handle editing and submission of a free-form response.
    fn handle_intervene_text_key(&mut self, key: KeyEvent) -> Option<RuntimeCommand> {
        match key.code {
            KeyCode::Enter => {
                // Submit the custom text and restore the original input.
                let text = self.input.clone();
                self.exit_intervene_text_mode();
                let sel = self.intervene_selection.unwrap_or(0);
                let custom = if text.is_empty() { None } else { Some(text) };
                self.complete_intervene(Some(sel), custom)
            }
            KeyCode::Esc => {
                // Cancel text mode — go back to navigation.
                self.exit_intervene_text_mode();
                None
            }
            KeyCode::Backspace => {
                if self.input_cursor > 0 {
                    let prev = self.prev_char_boundary();
                    self.input.remove(prev);
                    self.input_cursor = prev;
                }
                None
            }
            KeyCode::Delete => {
                if self.input_cursor < self.input.len() {
                    self.delete_at_cursor();
                }
                None
            }
            KeyCode::Left => {
                if self.input_cursor > 0 {
                    self.input_cursor = self.prev_char_boundary();
                }
                None
            }
            KeyCode::Right => {
                if self.input_cursor < self.input.len() {
                    self.input_cursor = self.next_char_boundary();
                }
                None
            }
            KeyCode::Home => {
                self.input_cursor = 0;
                None
            }
            KeyCode::End => {
                self.input_cursor = self.input.len();
                None
            }
            KeyCode::Char(c) => {
                self.input.insert(self.input_cursor, c);
                self.input_cursor += c.len_utf8();
                None
            }
            _ => None,
        }
    }

    /// Save the current input buffer before editing a free-form response.
    fn enter_intervene_text_mode(&mut self) {
        self.intervene_saved_input = std::mem::take(&mut self.input);
        self.intervene_saved_cursor = self.input_cursor;

        self.input_cursor = 0;
        self.intervene_text_mode = true;
    }

    /// Restores the input buffer from before custom-text mode and
    /// returns to navigation mode.
    fn exit_intervene_text_mode(&mut self) {
        self.input = std::mem::take(&mut self.intervene_saved_input);
        self.input_cursor = self.intervene_saved_cursor;

        self.intervene_saved_cursor = 0;
        self.intervene_text_mode = false;
    }

    /// Borrow the latest unanswered prompt for navigation and submission.
    fn intervene_options(&self) -> &[loomis_core::InterventionOption] {
        self.messages
            .iter()
            .rev()
            .find_map(|msg| match msg {
                ChatMessage::Intervene {
                    options,
                    responded: false,
                    ..
                } => Some(options.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Marks the last unresponded intervention as completed and returns
    /// the [`RuntimeCommand::InterventionResponse`].
    fn complete_intervene(
        &mut self,
        chosen: Option<usize>,
        custom_text: Option<String>,
    ) -> Option<RuntimeCommand> {
        self.intervene_selection = None;
        self.intervene_text_mode = false;
        let response = InterventionResponse {
            chosen,
            custom_text,
        };
        for msg in self.messages.iter_mut().rev() {
            if let ChatMessage::Intervene {
                request_id,
                responded,
                chosen,
                custom_text,
                ..
            } = msg
                && !*responded
            {
                *responded = true;
                *chosen = response.chosen;
                *custom_text = response.custom_text.clone();
                return Some(RuntimeCommand::InterventionResponse {
                    request_id: request_id.clone(),
                    response,
                });
            }
        }
        None
    }
}
