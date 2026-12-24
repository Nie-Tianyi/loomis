//! Route keyboard events to the current modal, completion popup or draft.
//! Only the active handler may consume a key or dispatch a runtime command.

mod commands;
mod completion;
mod images;
mod intervention;
mod navigation;
mod sessions;
mod submission;

use super::app::App;
use super::keyboard::{
    copy_shortcut_label, has_shortcut_modifier, is_cancel_shortcut, is_copy_shortcut,
    is_paste_shortcut,
};
use super::messages::ChatMessage;
use super::paste::normalize_newlines;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use loomis_core::RuntimeCommand;
use navigation::Direction;

impl App {
    /// `true` while a modal (thread picker, intervention prompt, shell
    /// confirmation, help overlay) owns keyboard input — the same set of
    /// intercepts [`App::handle_key`] applies at its top.
    pub(super) fn is_modal_active(&self) -> bool {
        self.thread_picker.is_some()
            || self.has_pending_intervene()
            || self.pending_shell_confirm.is_some()
            || self.show_help
    }

    /// Prefer a screenshot when present, falling back to ordinary text paste.
    ///
    /// Used by the Ctrl+V binding and by right-click paste in terminals
    /// that forward the right mouse button to the application.
    pub fn paste_from_clipboard(&mut self) {
        if self.is_modal_active() {
            return;
        }
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            self.show_notice("Clipboard unavailable".into());
            return;
        };
        match clipboard.get_image() {
            Ok(pixels) => match images::encode(pixels) {
                Ok(image) => self.attach_image(image),
                Err(error) => self.show_notice(error),
            },
            Err(_) => {
                if let Ok(text) = clipboard.get_text() {
                    self.handle_paste(&text);
                }
            }
        }
    }

    /// Handles pasted text from any source: a bracketed-paste event
    /// (Unix terminals), a coalesced key-event burst (Windows — see the
    /// event loop), or a direct clipboard read (Ctrl+V / right-click).
    ///
    /// A multi-line paste is stored in the [`super::paste::PasteStore`] and
    /// appears in the input as a compact `[Pasted text #N +M lines]`
    /// placeholder (Claude Code style); a single-line paste is inserted
    /// like typed text. The real content is restored on submit.
    pub fn handle_paste(&mut self, text: &str) {
        // A modal owns the input focus — pasting into it would insert text
        // its key handler doesn't expect, so the event is dropped.
        if self.is_modal_active() {
            tracing::trace!("Paste event dropped while a modal is active");
            return;
        }

        let normalized = normalize_newlines(text);
        if normalized.is_empty() {
            return;
        }

        let inserted = if normalized.contains('\n') {
            self.paste_store.add_text(normalized)
        } else {
            normalized
        };
        self.input.insert_str(self.input_cursor, &inserted);
        self.input_cursor += inserted.len();

        // A pasted `/`-prefix deserves the same completion popup as a
        // typed one.
        if !self.streaming && !self.slash_dismissed && self.input.starts_with('/') {
            self.update_slash_completion();
        }
    }
}

impl App {
    /// Processes a single key event. Returns `Some(RuntimeCommand)` when the
    /// key sequence triggers an action that needs the agent thread.
    ///
    /// Slash commands (`/stats`, `/tools`) are handled inline because they
    /// only need shared state already available on the TUI side.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<RuntimeCommand> {
        if self.thread_picker.is_some() {
            return self.handle_thread_picker_key(key);
        }

        if self.has_pending_intervene() {
            return self.handle_intervene_key(key);
        }

        if self.pending_shell_confirm.is_some() {
            return self.handle_shell_confirm_key(key);
        }

        if self.show_help {
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::F(1) => {
                    self.show_help = false;
                }
                _ => {} // swallow everything else while help is open
            }
            return None;
        }

        if key.code == KeyCode::F(1) {
            self.show_help = true;
            return None;
        }

        if self.slash_completion.is_some() {
            return self.handle_slash_completion_key(key);
        }

        match key.code {
            // Wildcard arms: the shortcut helpers accept any key code, so
            // they must run before the generic `Char(c)` insertion arm
            // below. The bindings are OS-native — Cmd+C/V on macOS,
            // Ctrl+C/V elsewhere (see [`super::keyboard`]).
            _ if is_paste_shortcut(&key) => {
                // Terminals that handle the paste chord themselves never
                // send this key (their paste arrives via bracketed paste /
                // a key-event burst instead). Terminals that DON'T forward
                // it — read the clipboard directly so paste works there too.
                self.paste_from_clipboard();
                None
            }
            _ if is_copy_shortcut(&key) || is_cancel_shortcut(&key) => {
                self.handle_copy_or_cancel(&key)
            }

            KeyCode::Enter if self.finishing => None,
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.input.insert(self.input_cursor, '\n');
                self.input_cursor += 1;
                None
            }
            KeyCode::Enter => self.submit_draft(),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.input.is_empty() && !self.streaming {
                    self.should_quit = true;
                    return Some(RuntimeCommand::Shutdown);
                }
                // Otherwise: delete forward
                self.delete_at_cursor();
                None
            }

            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.streaming {
                    return None;
                }
                // Retry leaves the current draft and history intact.
                Some(self.start_prompt(self.last_submitted_input.clone()?))
            }

            KeyCode::Esc => {
                // If there's a selection, clear it first.
                if self.selection.is_some() {
                    self.selection = None;
                    return None;
                }
                if self.streaming {
                    self.streaming = false;
                    return Some(RuntimeCommand::CancelGeneration);
                }
                None
            }

            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_add(8);
                self.auto_scroll = false;
                None
            }
            KeyCode::PageDown => {
                self.scroll_offset = self.scroll_offset.saturating_sub(8);
                if self.scroll_offset == 0 {
                    self.auto_scroll = true;
                }
                None
            }

            KeyCode::Up | KeyCode::Down => {
                self.navigate(if key.code == KeyCode::Up {
                    Direction::Up
                } else {
                    Direction::Down
                });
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

            KeyCode::Backspace => {
                if self.input_cursor > 0 {
                    // A paste placeholder is deleted atomically: it stands
                    // for content held in the paste store, so the text and
                    // the stored block are dropped together.
                    let placeholder = self
                        .paste_store
                        .placeholder_suffix(&self.input[..self.input_cursor]);
                    if let Some(placeholder) = placeholder {
                        let placeholder_start = self.input_cursor - placeholder.len();
                        self.input.drain(placeholder_start..self.input_cursor);
                        self.input_cursor = placeholder_start;
                        self.paste_store.remove_by_placeholder(&placeholder);
                    } else {
                        let prev = self.prev_char_boundary();
                        self.input.remove(prev);
                        self.input_cursor = prev;
                    }
                }
                // Editing the filter text starts a new completion session.
                self.slash_dismissed = false;
                None
            }
            KeyCode::Delete => {
                if self.input_cursor < self.input.len() {
                    self.delete_at_cursor();
                }
                None
            }

            KeyCode::Char(c) => {
                // Unbound modifier+letter chords are shortcuts we don't
                // handle, not text — crossterm reports them as Char(c) +
                // CONTROL (plus SUPER on macOS), and without this guard
                // they'd insert a literal letter (Ctrl+Z inserting 'z',
                // Cmd+Z inserting 'z' on macOS).
                if has_shortcut_modifier(&key) {
                    return None;
                }

                // `?` on an empty, idle input opens the help overlay
                // instead of inserting a character (Nielsen #10).
                if c == '?' && self.input.is_empty() && !self.streaming {
                    self.show_help = true;
                    return None;
                }

                // On some terminals Shift+Enter sends a newline char
                // (handled above via Enter). Plain char insertion:
                self.input.insert(self.input_cursor, c);
                self.input_cursor += c.len_utf8();

                // Activate slash completion when typing a `/` prefix.
                if !self.streaming && !self.slash_dismissed && self.input.starts_with('/') {
                    self.update_slash_completion();
                }
                None
            }

            _ => None,
        }
    }
}

impl App {
    /// Handles the copy / cancel chord — the platform-sensitive part of
    /// `Ctrl+C`-style handling (see [`super::keyboard`]).
    ///
    /// Priority order (first match wins):
    /// 1. **Copy** — a finalized text selection + the platform copy
    ///    shortcut (`Cmd+C` on macOS, `Ctrl+C` elsewhere).
    /// 2. **Cancel** — the agent is streaming + the cancel shortcut
    ///    (`Ctrl+C` on every platform).
    /// 3. **Hint** — idle; point at the real exit bindings instead of
    ///    quitting (Nielsen #4: consistency).
    fn handle_copy_or_cancel(&mut self, key: &KeyEvent) -> Option<RuntimeCommand> {
        // Copy the selection to the system clipboard and clear the
        // highlight. On macOS this fires for Cmd+C only — Ctrl+C never
        // copies there, it stays the pure interrupt key. (Terminals that
        // intercept Cmd+C never send it here at all; on macOS the
        // selection is also copied on mouse-up — see [`App::handle_mouse_event`].)
        if is_copy_shortcut(key)
            && let Some(ref sel) = self.selection
            && !sel.dragging
        {
            self.copy_selection_to_clipboard();
            self.selection = None;
            return None;
        }

        // Cancel streaming — the "interrupt" chord.
        if is_cancel_shortcut(key) {
            if self.streaming {
                self.streaming = false;
                return Some(RuntimeCommand::CancelGeneration);
            }
            // Idle: Ctrl+C does NOT quit — the key means copy/cancel
            // everywhere (Nielsen #4). Point at the real exit bindings;
            // on macOS also name the copy key since it differs from Ctrl+C.
            let content = if cfg!(target_os = "macos") {
                format!(
                    "Press Ctrl+D to exit, or type /exit. ({} copies selected text)",
                    copy_shortcut_label()
                )
            } else {
                "Press Ctrl+D to exit, or type /exit.".into()
            };
            self.messages.push(ChatMessage::System {
                content,
                timestamp: ChatMessage::now_timestamp(),
            });
        }
        None
    }
}
impl App {
    /// Returns the byte position of the previous UTF-8 char boundary.
    fn prev_char_boundary(&self) -> usize {
        if self.input_cursor == 0 {
            return 0;
        }
        let mut pos = self.input_cursor - 1;
        while !self.input.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }

    /// Returns the byte position of the next UTF-8 char boundary.
    fn next_char_boundary(&self) -> usize {
        if self.input_cursor >= self.input.len() {
            return self.input.len();
        }
        let mut pos = self.input_cursor + 1;
        while pos < self.input.len() && !self.input.is_char_boundary(pos) {
            pos += 1;
        }
        pos
    }

    /// Deletes the character at (after) the cursor position.
    fn delete_at_cursor(&mut self) {
        if self.input_cursor < self.input.len() {
            let next = self.next_char_boundary();
            self.input.drain(self.input_cursor..next);
        }
    }
}
