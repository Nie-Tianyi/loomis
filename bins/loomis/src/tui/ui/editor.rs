//! Draw the draft and measure cursor placement from the same visual rows.
//! Empty lines and trailing newlines each reserve a prompt row.
use super::{App, width::split_at_display_width};
use crate::tui::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use std::sync::atomic::Ordering;
use unicode_width::UnicodeWidthStr;

/// Renders the text input area with a border and cursor.
/// Supports multi-line input — displays all lines, with cursor
/// highlighting on the active line.
pub(super) fn draw_input(frame: &mut Frame, area: Rect, app: &App) {
    let has_intervene = app.has_pending_intervene();
    let plan_active = app.plan_mode.active.load(Ordering::SeqCst);
    let spinner_icon = theme::SPINNER_FRAMES[app.spinner_frame % theme::SPINNER_FRAMES.len()];

    // Title/border reflect the current interaction mode (Nielsen #1):
    // intervention > shell confirm > plan mode > streaming > idle.
    let (style, title) = if has_intervene && app.intervene_text_mode {
        (
            Style::default().fg(theme::BORDER_CHOOSE),
            " Answer ".to_string(),
        )
    } else if has_intervene {
        (
            Style::default().fg(theme::BORDER_CHOOSE),
            " Choose ".to_string(),
        )
    } else if app.pending_shell_confirm.is_some() {
        (
            Style::default().fg(theme::BORDER_CONFIRM),
            " Confirm Shell ".to_string(),
        )
    } else if app.finishing {
        (
            Style::default().fg(theme::BORDER_INPUT),
            format!(" {spinner_icon} Finishing "),
        )
    } else if plan_active && app.streaming {
        (
            Style::default().fg(theme::BORDER_PLAN),
            format!(" [PLAN] {spinner_icon} Inject "),
        )
    } else if plan_active {
        (
            Style::default().fg(theme::BORDER_PLAN),
            " [PLAN] Input ".to_string(),
        )
    } else if app.streaming {
        (
            Style::default().fg(theme::BORDER_INJECT),
            format!(" {spinner_icon} Inject "),
        )
    } else {
        (
            Style::default().fg(theme::BORDER_INPUT),
            " Input ".to_string(),
        )
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(style);

    // Show a hint when the input is empty
    let lines: Vec<Line<'_>> = if app.pending_shell_confirm.is_some() {
        vec![
            Line::from(Span::raw(" ")),
            Line::from(Span::styled(
                " y/Enter run  ·  n/Esc cancel",
                theme::hint_style(),
            )),
        ]
    } else if app.input.is_empty() && has_intervene && app.intervene_text_mode {
        vec![
            Line::from(Span::raw(" ")),
            Line::from(Span::styled(
                " Type your response and press Enter. Esc to go back.",
                theme::hint_style(),
            )),
        ]
    } else if app.input.is_empty() && has_intervene {
        vec![
            Line::from(Span::raw(" ")),
            Line::from(Span::styled(
                " ↑↓ to navigate  ·  Enter to select  ·  Esc to cancel",
                theme::hint_style(),
            )),
        ]
    } else if app.input.is_empty() && app.streaming {
        vec![
            Line::from(Span::raw(" ")),
            Line::from(Span::styled(
                if app.finishing {
                    " You can draft your next message. Press Enter once the run finishes."
                } else {
                    " Type to inject a hint while the agent is running. Enter to send."
                },
                theme::hint_style(),
            )),
        ]
    } else if app.input.is_empty() && !app.streaming {
        vec![
            Line::from(Span::raw(" ")),
            Line::from(Span::styled(
                " Type a message and press Enter. Shift+Enter for newline. /help for commands.",
                theme::hint_style(),
            )),
        ]
    } else {
        build_input_lines(&app.input, area.width.saturating_sub(2))
    };

    // Clear residual characters from previous frame before rendering.
    frame.render_widget(Clear, area);

    // Lines are pre-wrapped (build_input_lines) so each Line is exactly one
    // visual row; the scroll offset is a direct row offset. Manual wrapping
    // keeps the cursor placement in draw() exact.
    let paragraph = Paragraph::new(lines)
        .scroll((app.input_scroll_offset as u16, 0))
        .block(block);
    frame.render_widget(paragraph, area);
}

/// The `"> "` prompt prefix span, styled consistently on every input row.
fn prefix_span() -> Span<'static> {
    Span::styled(
        theme::ICON_USER,
        Style::default()
            .fg(theme::ACCENT)
            .add_modifier(Modifier::BOLD),
    )
}

/// A borrowed row with its byte position in the unwrapped draft.
struct DraftRow<'a> {
    /// UTF-8 byte offset of the first character.
    start: usize,
    /// Text excluding the prompt and newline.
    text: &'a str,
    /// Only the first row of each logical line carries a prompt.
    prompt: bool,
}

/// Yield each visual row once, including on terminals narrower than a glyph.
fn draft_rows(input: &str, width: u16) -> impl Iterator<Item = DraftRow<'_>> {
    let columns = usize::from(width).max(1);
    let mut line_start = 0;
    input.split('\n').flat_map(move |line| {
        let mut start = line_start;
        line_start += line.len() + 1;
        let mut remaining = line;
        let mut prompt = true;
        std::iter::from_fn(move || {
            if !prompt && remaining.is_empty() {
                return None;
            }
            let capacity = if prompt {
                columns.saturating_sub(2).max(1)
            } else {
                columns
            };
            let (text, rest) = split_at_display_width(remaining, capacity);
            let row = DraftRow {
                start,
                text,
                prompt,
            };
            remaining = rest;
            start += text.len();
            prompt = false;
            Some(row)
        })
    })
}

/// Render prompt spans only at logical line starts.
pub(super) fn build_input_lines(input: &str, width: u16) -> Vec<Line<'_>> {
    draft_rows(input, width)
        .map(|row| {
            if row.prompt {
                Line::from(vec![prefix_span(), Span::raw(row.text)])
            } else {
                Line::from(row.text)
            }
        })
        .collect()
}

impl App {
    /// Keeps the input-area scroll offset so the cursor row stays inside
    /// the visible window: scrolls up when the cursor passes the top,
    /// scrolls down when it passes the bottom. No-op while the input fits.
    pub fn update_input_scroll_offset(&mut self, cursor_visual_row: u16, visible_rows: u16) {
        let cursor = cursor_visual_row as usize;
        let visible = visible_rows as usize;
        if cursor < self.input_scroll_offset {
            self.input_scroll_offset = cursor;
        } else if cursor >= self.input_scroll_offset + visible {
            self.input_scroll_offset = cursor.saturating_sub(visible.saturating_sub(1));
        }
    }
}
/// Layout metrics for the wrapped input area, computed by [`input_metrics`].
pub(super) struct InputMetrics {
    /// Total visual rows the input occupies (always ≥ 1).
    pub(super) rows: usize,
    /// 0-based visual row of the cursor.
    pub(super) cursor_row: usize,
    /// Display column of the cursor within its row — includes the 2-col
    /// prompt prefix when the row is the first row of a logical line.
    pub(super) cursor_col: usize,
}

/// Measure the UTF-8 cursor in display columns. At a soft wrap, the next
/// row owns the boundary. A newline belongs to the preceding row.
pub(super) fn input_metrics(input: &str, cursor: usize, width: u16) -> InputMetrics {
    let mut metrics = InputMetrics {
        rows: 0,
        cursor_row: 0,
        cursor_col: 0,
    };
    for row in draft_rows(input, width) {
        if let Some(offset) = cursor.checked_sub(row.start)
            && let Some(prefix) = row.text.get(..offset)
        {
            metrics.cursor_row = metrics.rows;
            metrics.cursor_col = prefix.width() + if row.prompt { 2 } else { 0 };
        }
        metrics.rows += 1;
    }
    metrics
}
