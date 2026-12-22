//! Translate mouse coordinates into selected text using the last drawn frame.
//! Clipboard failures are reported in the chat.

use super::{App, ChatMessage, SelectionState};
use unicode_width::UnicodeWidthStr;
/// Extracts the substring of `text` covered by the display-column range
/// `[start_col, end_col)`.
///
/// Display columns are terminal cells, not bytes: a CJK character occupies
/// two columns. A character whose cells only *partially* overlap the range
/// is included in full — half a glyph can neither be displayed nor
/// meaningfully copied.
pub(super) fn slice_by_display_columns(text: &str, start_col: usize, end_col: usize) -> String {
    if start_col >= end_col || text.is_empty() {
        return String::new();
    }

    let mut selected_byte_start: Option<usize> = None;
    let mut selected_byte_end: usize = 0;
    let mut column: usize = 0;

    for (byte_index, ch) in text.char_indices() {
        let char_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        let char_end_column = column + char_width;
        // The character is selected when its cells overlap the range.
        if char_end_column > start_col && column < end_col {
            if selected_byte_start.is_none() {
                selected_byte_start = Some(byte_index);
            }
            selected_byte_end = byte_index + ch.len_utf8();
        }
        column = char_end_column;
    }

    match selected_byte_start {
        Some(start) => text[start..selected_byte_end].to_string(),
        None => String::new(),
    }
}

impl App {
    /// Extracts exactly the text covered by the current selection.
    ///
    /// Slices the per-frame [`App::rendered_chat_lines`] cache by display
    /// column, so the clipboard receives what was visibly highlighted —
    /// including the timestamp and `>` prefixes the user saw selected.
    pub fn get_selection_text(&self) -> String {
        let sel = match &self.selection {
            Some(s) if !s.dragging => s,
            _ => return String::new(),
        };
        let (start_line, start_col, end_line, end_col) = sel.ordered_bounds();

        let lines = &self.rendered_chat_lines;
        if start_line >= lines.len() {
            return String::new();
        }
        // The selection may point past the end after new content arrived.
        let last_line = end_line.min(lines.len() - 1);

        let mut selected_parts: Vec<String> = Vec::new();
        for (line_index, line_text) in lines
            .iter()
            .enumerate()
            .skip(start_line)
            .take(last_line - start_line + 1)
        {
            let part = if line_index == start_line && line_index == last_line {
                // Single-line selection: slice out the column range.
                slice_by_display_columns(line_text, start_col, end_col)
            } else if line_index == start_line {
                // First line of a multi-line selection: start column → EOL.
                let line_width = UnicodeWidthStr::width(line_text.as_str());
                slice_by_display_columns(line_text, start_col, line_width)
            } else if line_index == last_line {
                // Last line: BOL → end column.
                slice_by_display_columns(line_text, 0, end_col)
            } else {
                // Middle lines are selected in full.
                line_text.clone()
            };
            selected_parts.push(part);
        }

        selected_parts.join("\n")
    }

    /// Copies the finalized selection to the system clipboard. No-op when
    /// there is no finalized selection or it holds no text.
    ///
    /// Shared by the copy shortcut (`Cmd+C` on macOS, `Ctrl+C` elsewhere)
    /// and — on macOS — by selection completion, where the terminal
    /// intercepts the copy key and the text must be copied the moment the
    /// selection is made (the native "select = copy" behaviour).
    pub fn copy_selection_to_clipboard(&mut self) {
        // `get_selection_text` returns an empty string when there is no
        // finalized selection or it covers no text — both are no-ops.
        let text = self.get_selection_text();
        if text.is_empty() {
            return;
        }
        match arboard::Clipboard::new() {
            Ok(mut clipboard) => {
                let _ = clipboard.set_text(text);
            }
            Err(e) => {
                self.messages.push(ChatMessage::System {
                    content: format!("Clipboard error: {e}"),
                    timestamp: ChatMessage::now_timestamp(),
                });
            }
        }
    }

    /// Clears the current selection.
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Checks whether terminal coordinates (col, row) fall inside the chat
    /// inner area (i.e. inside the border of the chat block).
    fn is_in_chat_area(&self, col: u16, row: u16) -> bool {
        let block = ratatui::widgets::Block::default().borders(ratatui::widgets::Borders::ALL);
        let inner = block.inner(self.chat_area);
        col >= inner.x
            && col < inner.x + inner.width
            && row >= inner.y
            && row < inner.y + inner.height
    }

    /// Converts terminal screen coordinates to a `(line, display_column)`
    /// position in the wrapped `rendered_chat_lines` vec.
    fn screen_to_position(&self, col: u16, row: u16) -> (usize, usize) {
        let block = ratatui::widgets::Block::default().borders(ratatui::widgets::Borders::ALL);
        let inner = block.inner(self.chat_area);
        let visible_row = (row.saturating_sub(inner.y)) as usize;
        let max_scroll = self
            .total_rendered_lines
            .saturating_sub(self.visible_chat_height);
        let scroll = max_scroll
            .saturating_sub(self.scroll_offset)
            .min(max_scroll);
        let line_index = scroll + visible_row;
        let display_column = col.saturating_sub(inner.x) as usize;
        (line_index, display_column)
    }

    /// Handles a crossterm mouse event for text selection (Left click/drag/up)
    /// and scroll wheel. Called from the event loop.
    pub fn handle_mouse_event(&mut self, event: &crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};

        let col = event.column;
        let row = event.row;

        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.is_in_chat_area(col, row) {
                    let (line_index, display_column) = self.screen_to_position(col, row);
                    self.selection = Some(SelectionState {
                        start_line: line_index,
                        start_col: display_column,
                        end_line: line_index,
                        end_col: display_column,
                        dragging: true,
                    });
                } else {
                    // Click outside chat area clears selection.
                    self.selection = None;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let (line_index, display_column) = self.screen_to_position(col, row);
                if let Some(ref mut sel) = self.selection
                    && sel.dragging
                {
                    sel.end_line = line_index;
                    sel.end_col = display_column;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let is_completed_selection = if let Some(ref mut sel) = self.selection {
                    sel.dragging = false;
                    // A click without movement is not a selection — dropping
                    // it keeps an accidental click from hijacking the next
                    // Ctrl+C (which would copy one line instead of
                    // cancelling the stream).
                    sel.start_line != sel.end_line || sel.start_col != sel.end_col
                } else {
                    false
                };
                if is_completed_selection && cfg!(target_os = "macos") {
                    // macOS terminals swallow the Cmd+C menu shortcut at
                    // the terminal level, so the app never receives the
                    // copy key. Copy the selection as it completes — the
                    // native terminal "select = copy" behaviour — so
                    // selected text reaches the clipboard regardless.
                    self.copy_selection_to_clipboard();
                } else if !is_completed_selection && self.selection.is_some() {
                    self.selection = None;
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                // Windows terminal convention: right-click pastes. Only
                // terminals that forward the right button to the
                // application reach this arm — terminals that inject the
                // clipboard themselves (legacy conhost, Windows Terminal)
                // deliver the paste as a key-event burst instead, which
                // the event loop coalesces.
                self.paste_from_clipboard();
            }
            MouseEventKind::ScrollUp => {
                self.scroll_offset = self.scroll_offset.saturating_add(4);
                self.auto_scroll = false;
            }
            MouseEventKind::ScrollDown => {
                self.scroll_offset = self.scroll_offset.saturating_sub(4);
                if self.scroll_offset == 0 {
                    self.auto_scroll = true;
                }
            }
            _ => {}
        }
    }
}
