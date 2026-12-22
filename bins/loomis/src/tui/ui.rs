//! Lay out the chat, draft and status bar. Paint overlays last so that
//! mouse coordinates and the hardware cursor refer to the same frame.

mod chat;
mod editor;
mod message;
mod overlays;
mod status;
#[cfg(test)]
mod tests;
mod width;

use super::app::App;
use chat::draw_chat;
use editor::{draw_input, input_metrics};
use overlays::{draw_help_overlay, draw_slash_completion, draw_thread_picker};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
};
use status::draw_status;

/// Minimum visible text rows in the input area (before borders).
const MIN_INPUT_ROWS: u16 = 3;
/// Maximum visible text rows — beyond this the input area scrolls.
const MAX_INPUT_ROWS: u16 = 15;

/// Entry point called from the event loop on every frame.
///
/// Splits the terminal into three vertical regions and delegates to
/// [`draw_chat`], [`draw_input`], and [`draw_status`].
pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();

    // Rebuild line counts for accurate scrolling computation
    app.rebuild_line_counts(area.width);

    // The input area grows with its content (wrapped rows), capped at
    // MAX_INPUT_ROWS — beyond that it scrolls (see draw_input). Input text
    // is wrapped manually (like the chat area) so cursor placement is exact;
    // `input_width` is the text width inside the input's border block.
    let input_width = area.width.saturating_sub(2).max(1);
    let metrics = input_metrics(&app.input, app.input_cursor, input_width);
    // Cap against the terminal height too (rows + 2 border + 1 status bar)
    // so the status bar never gets pushed off screen on short terminals.
    let max_rows = MAX_INPUT_ROWS.min(area.height.saturating_sub(4).max(MIN_INPUT_ROWS));
    let input_rows = (metrics.rows as u16).clamp(MIN_INPUT_ROWS, max_rows).max(1);

    let layout = Layout::vertical([
        Constraint::Fill(1),                // chat
        Constraint::Length(input_rows + 2), // input (rows + border)
        Constraint::Length(1),              // status bar
    ])
    .split(area);

    // Cache chat area for mouse coordinate mapping.
    app.chat_area = layout[0];

    // Keep the cursor row within the visible input window (follows the
    // cursor like the chat scroll offset).
    app.update_input_scroll_offset(metrics.cursor_row as u16, input_rows);

    draw_chat(frame, layout[0], app);
    draw_input(frame, layout[1], app);
    draw_status(frame, layout[2], app);

    // ── Slash Completion Popup ─────────────────────────────────
    if let Some(ref sc) = app.slash_completion {
        draw_slash_completion(frame, layout[1], sc);
    }

    // ── Thread Picker Overlay ──────────────────────────────────
    if let Some(ref picker) = app.thread_picker {
        draw_thread_picker(frame, area, picker);
    }

    // ── Help Overlay ───────────────────────────────────────────
    if app.show_help {
        draw_help_overlay(frame, area);
    }

    // Place the hardware cursor inside the input area. `metrics.cursor_col`
    // already includes the 2-col prompt prefix on row 0; add only the 1-col
    // left border. Subtract the scroll offset so the cursor follows the
    // visible window.
    frame.set_cursor_position((
        layout[1].x + 1 + metrics.cursor_col as u16,
        layout[1].y
            + 1
            + (metrics.cursor_row as u16).saturating_sub(app.input_scroll_offset as u16),
    ));
}
