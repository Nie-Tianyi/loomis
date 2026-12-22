//! Filter and accept slash suggestions. Unhandled keys return to the editor.
use super::{App, KeyCode, KeyEvent, RuntimeCommand, has_shortcut_modifier};
use crate::tui::messages::{CommandInfo, SLASH_COMMANDS, SlashCompletionState};
impl App {
    /// Recomputes the completion popup contents from the current input.
    ///
    /// Called after every character insertion while the input starts with
    /// `/`. Shows all commands on a bare `/`, filters by name prefix as the
    /// user types, and closes the popup when nothing matches.
    pub(super) fn update_slash_completion(&mut self) {
        let Some(prefix) = self.input.strip_prefix('/') else {
            self.slash_completion = None;
            return;
        };
        let filter = prefix.to_lowercase();
        let matches: Vec<&'static CommandInfo> = SLASH_COMMANDS
            .iter()
            .filter(|c| filter.is_empty() || c.name.starts_with(&filter))
            .collect();

        if matches.is_empty() {
            self.slash_completion = None;
            return;
        }

        // Keep the previous selection when it's still in range.
        let selected = self
            .slash_completion
            .as_ref()
            .map(|s| s.selected.min(matches.len() - 1))
            .unwrap_or(0);
        self.slash_completion = Some(SlashCompletionState { matches, selected });
    }

    /// Replaces the input with the full command name of the currently
    /// highlighted completion entry.
    fn accept_slash_completion(&mut self) {
        if let Some(ref sc) = self.slash_completion
            && let Some(cmd) = sc.matches.get(sc.selected)
        {
            self.input = format!("/{} ", cmd.name);
            self.input_cursor = self.input.len();
        }
        self.slash_completion = None;
    }

    /// Key handling while the completion popup is open.
    ///
    /// Navigation keys are consumed by the popup; printable characters and
    /// Backspace edit the filter and re-filter; Esc dismisses without
    /// touching the input; Tab/Right accepts; Enter accepts and submits.
    pub(super) fn handle_slash_completion_key(&mut self, key: KeyEvent) -> Option<RuntimeCommand> {
        match key.code {
            KeyCode::Esc => {
                // Dismiss the popup only — the typed text stays. Further
                // typing won't reopen it until the filter text changes.
                self.slash_completion = None;
                self.slash_dismissed = true;
                None
            }
            KeyCode::Up => {
                if let Some(ref mut sc) = self.slash_completion {
                    sc.selected = sc.selected.saturating_sub(1);
                }
                None
            }
            KeyCode::Down => {
                if let Some(ref mut sc) = self.slash_completion {
                    sc.selected = (sc.selected + 1).min(sc.matches.len().saturating_sub(1));
                }
                None
            }
            KeyCode::Tab | KeyCode::Right => {
                // Accept the highlighted command, keep editing.
                self.accept_slash_completion();
                None
            }
            KeyCode::Enter => {
                // Commands with required arguments (`/rename <title>`) are
                // accepted but not submitted — the user still has to type
                // the argument (Nielsen #5: error prevention).
                let needs_args = self
                    .slash_completion
                    .as_ref()
                    .and_then(|sc| sc.matches.get(sc.selected))
                    .map(|cmd| cmd.usage.contains('<'))
                    .unwrap_or(false);
                self.accept_slash_completion();
                if needs_args {
                    None
                } else {
                    self.handle_key(KeyEvent::new(
                        KeyCode::Enter,
                        crossterm::event::KeyModifiers::NONE,
                    ))
                }
            }
            KeyCode::Backspace => {
                if self.input_cursor > 0 {
                    let prev = self.prev_char_boundary();
                    self.input.remove(prev);
                    self.input_cursor = prev;
                }
                // Deleted past the `/`? Close for good this session.
                if !self.input.starts_with('/') {
                    self.slash_completion = None;
                } else {
                    self.update_slash_completion();
                }
                None
            }
            // A modified chord (Ctrl+letter, or Cmd+letter on macOS) is a
            // shortcut, not text — re-dispatch so the main handler can
            // interpret it instead of inserting the letter.
            KeyCode::Char(c) if !has_shortcut_modifier(&key) => {
                self.input.insert(self.input_cursor, c);
                self.input_cursor += c.len_utf8();
                self.update_slash_completion();
                None
            }
            // Anything else (Home/End/Left/PgUp/…): close the popup and
            // re-dispatch through the normal handler.
            _ => {
                self.slash_completion = None;
                self.handle_key(key)
            }
        }
    }
}
