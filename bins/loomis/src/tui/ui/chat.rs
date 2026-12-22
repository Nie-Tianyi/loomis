//! Render the scrollable transcript and cache its visible geometry for selection.
use super::{
    App,
    message::message_to_lines,
    width::{truncate_to_width, wrap_to_width},
};
use crate::tui::theme;
use crate::tui::{
    messages::{AssistantStatus, ChatMessage, ToolCallState},
    welcome,
};
use loomis_core::CallOrigin;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Text},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

/// Renders the scrollable conversation history with a right-edge scrollbar.
///
/// Lines are built once at a conservative width (reserving 1 column for the
/// scrollbar). When no scrollbar is needed the paragraph area expands to the
/// full width — the reserved column simply stays blank. This avoids a
/// dual-pass over all messages and keeps scroll math consistent.
///
/// The entire `area` is cleared before rendering so that scrollbar
/// appear/disappear transitions never leave residual characters at the
/// right edge.
pub(super) fn draw_chat(frame: &mut Frame, area: Rect, app: &mut App) {
    // Show the current thread name in the border title so the user always
    // knows which conversation they're in (Nielsen #1: system status).
    let thread = app
        .conversation_title
        .as_deref()
        .map(|t| truncate_to_width(t, 40))
        .unwrap_or_else(|| "new".to_string());
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Chat — {thread} "))
        .border_style(Style::default().fg(theme::BORDER));

    let inner = block.inner(area);
    let visible_height = inner.height.max(1) as usize;

    // Always reserve 1 column for the scrollbar so we only build lines
    // once. When no scrollbar is needed the extra column stays blank —
    // a negligible cost that eliminates dual-pass markdown rendering.
    let text_width = inner.width.saturating_sub(1).max(1);

    let raw_lines: Vec<Line<'_>> = app
        .messages
        .iter()
        .flat_map(|msg| {
            message_to_lines(
                msg,
                text_width,
                app.intervene_selection,
                app.spinner_frame,
                &app.subagent_names,
            )
        })
        .collect();
    let all_lines = wrap_to_width(raw_lines, text_width);
    let total_lines = all_lines.len();
    let has_scrollbar = total_lines > visible_height;
    // Cache for mouse-to-line coordinate mapping.
    app.total_rendered_lines = total_lines;
    app.visible_chat_height = visible_height;
    // Cache each wrapped line's plain text so selection copy can slice
    // exactly the highlighted display columns (see App::get_selection_text).
    app.rendered_chat_lines = all_lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();

    // When scrollbar is visible, shrink the paragraph's rendering area by
    // 1 column so text and scrollbar don't overlap.
    let para_area = if has_scrollbar {
        Rect {
            width: area.width.saturating_sub(1).max(3),
            ..area
        }
    } else {
        area
    };

    // Compute scroll offset (offset = 0 means "show the bottom").
    let max_scroll = total_lines.saturating_sub(visible_height);
    let scroll = (max_scroll.saturating_sub(app.scroll_offset)).min(max_scroll) as u16;

    // Clear the FULL area so that residual characters from scrollbar
    // transitions cannot survive. The paragraph + scrollbar will
    // re-draw everything that should be visible.
    frame.render_widget(Clear, area);

    let paragraph = Paragraph::new(Text::from(all_lines))
        .block(block)
        .scroll((scroll, 0));

    frame.render_widget(paragraph, para_area);

    // ── Scrollbar — drawn in the rightmost column of `area` ──────
    if has_scrollbar {
        let scrollbar_x = area.x + area.width.saturating_sub(1);
        let scrollbar_area = Rect {
            x: scrollbar_x,
            y: inner.y,
            width: 1,
            height: inner.height,
        };

        // Scrollbar column was already cleared by the area-level Clear
        // above; clearing again is a cheap no-op for defense-in-depth.
        frame.render_widget(Clear, scrollbar_area);

        let thumb_pos = if total_lines == 0 {
            0.0
        } else {
            (scroll as f64) / (total_lines as f64)
        };
        let thumb_size = (visible_height as f64 / total_lines as f64).clamp(0.1, 1.0);

        let thumb_top = (thumb_pos * (visible_height as f64 - 1.0).max(0.0)).round() as u16;
        let thumb_height = ((thumb_size * visible_height as f64).round() as u16).max(1);

        for row in 0..inner.height {
            let y = scrollbar_area.y + row;
            if row >= thumb_top && row < thumb_top + thumb_height {
                frame.buffer_mut().set_string(
                    scrollbar_area.x,
                    y,
                    theme::SCROLL_THUMB,
                    Style::default().fg(theme::SCROLLBAR_THUMB),
                );
            } else {
                frame.buffer_mut().set_string(
                    scrollbar_area.x,
                    y,
                    theme::SCROLL_TRACK,
                    Style::default()
                        .fg(theme::SCROLLBAR_TRACK)
                        .add_modifier(Modifier::DIM),
                );
            }
        }
    }

    // ── Selection highlight overlay ────────────────────────────
    if let Some(ref sel) = app.selection {
        let (start_line, start_col, end_line, end_col) = sel.ordered_bounds();
        let highlight_bg = theme::SELECTION_BG;
        // Middle lines of a multi-line selection are highlighted to the
        // full text width; only the first/last lines are column-clipped.
        let full_width = inner.width as usize;

        for visible_row in 0..visible_height {
            let actual_line = scroll as usize + visible_row;
            if actual_line < start_line || actual_line > end_line {
                continue;
            }
            let (col_start, col_end) = if actual_line == start_line && actual_line == end_line {
                (start_col, end_col)
            } else if actual_line == start_line {
                (start_col, full_width)
            } else if actual_line == end_line {
                (0, end_col)
            } else {
                (0, full_width)
            };

            let y = inner.y + visible_row as u16;
            for column_offset in col_start..col_end.min(full_width) {
                let x = inner.x + column_offset as u16;
                if let Some(cell) = frame.buffer_mut().cell_mut((x, y))
                    && cell.symbol() != " "
                {
                    cell.bg = highlight_bg;
                }
            }
        }
    }
}
impl App {
    /// Rebuilds the per-message line-count cache for scroll computation.
    ///
    /// Called once per frame from [`super::draw`]. Uses a simple heuristic:
    /// each message is at least 1 line, plus extra lines for long text
    /// that wraps at the current terminal width.
    pub fn rebuild_line_counts(&mut self, area_width: u16) {
        self.line_counts = self
            .messages
            .iter()
            .map(|msg| estimate_lines(msg, area_width))
            .collect();
    }
}
/// Heuristic: count `\n` + estimate wrapped lines.
/// Uses terminal display width so CJK characters are counted as 2 columns.
pub(super) fn estimate_lines(msg: &ChatMessage, width: u16) -> usize {
    let w = width.max(1) as usize;

    let raw = match msg {
        ChatMessage::User { content, .. } => {
            format!("> {content}")
        }
        ChatMessage::Assistant {
            content,
            status: AssistantStatus::Interrupted,
            ..
        } => format!("Assistant [Interrupted]\n{content}"),
        ChatMessage::Assistant { content, .. } => content.clone(),
        ChatMessage::Reasoning { content, .. } => content.clone(),
        ChatMessage::ToolCall {
            name,
            args,
            state,
            origin,
            ..
        } => {
            let is_user = matches!(origin, CallOrigin::User);
            match state {
                ToolCallState::Running => {
                    if is_user {
                        format!("$ {args}\nRunning…")
                    } else {
                        format!("  🔧 {name} {args}")
                    }
                }
                ToolCallState::Complete(output) => {
                    if is_user {
                        format!("$ {args}\n{output}")
                    } else {
                        format!("  ✓ {name} → {output}")
                    }
                }
                ToolCallState::Rejected(reason) => {
                    format!("  ⊘ {name} → {reason}")
                }
                ToolCallState::Error(error) => {
                    format!("  ✗ {name} → {error}")
                }
            }
        }
        ChatMessage::System { content, .. } => format!("  ℹ {content}"),
        // The banner is ASCII art — its visual line count is exact, no wrapping.
        // `estimate_lines` receives the full chat width, while `render` sees
        // the inner text width (borders + scrollbar) — align the threshold
        // decision by subtracting the same 3 columns.
        ChatMessage::Welcome { .. } => return welcome::line_count(width.saturating_sub(3)),
        ChatMessage::Intervene {
            title,
            description,
            options,
            responded,
            chosen,
            custom_text,
            ..
        } => {
            if *responded {
                if let Some(idx) = chosen {
                    let label = options
                        .get(*idx)
                        .map(|option| option.label())
                        .unwrap_or("?");
                    if let Some(text) = custom_text {
                        format!("  ✓ {title} → {label}: {text}")
                    } else {
                        format!("  ✓ {title} → {label}")
                    }
                } else {
                    format!("  ✓ {title} → Cancelled")
                }
            } else {
                let opts = options
                    .iter()
                    .map(|option| option.label())
                    .collect::<Vec<_>>()
                    .join(" / ");
                format!("  ⚡ {title}\n{description}\n  [{opts}]")
            }
        }
        ChatMessage::Error { content, .. } => content.clone(),
    };

    let mut lines = 0usize;
    for line in raw.lines() {
        if line.is_empty() {
            lines += 1;
        } else {
            // Use Unicode display width, not byte length
            let display_width = UnicodeWidthStr::width(line).max(1);
            lines += display_width.div_ceil(w);
        }
    }
    lines.max(1)
}
