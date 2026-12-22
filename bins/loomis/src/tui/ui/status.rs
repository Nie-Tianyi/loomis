//! Format the current runtime snapshot and fit it to the status bar.
use super::{App, width::truncate_to_width};
use crate::tui::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use std::sync::atomic::Ordering;
use unicode_width::UnicodeWidthStr;
/// Renders the single-line status bar at the bottom with better styling.
pub(super) fn draw_status(frame: &mut Frame, area: Rect, app: &App) {
    let (left_spans, accent_text, right) = build_status_content(app);

    let left_width: usize = left_spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let accent_width = UnicodeWidthStr::width(accent_text.as_str());
    let right_width = UnicodeWidthStr::width(right.as_str());
    let total_space = area.width as usize;

    // When space runs out, drop the right-side hint first — it is
    // nice-to-have, while the left side carries the actual state.
    let right = if left_width + accent_width + right_width + 1 > total_space {
        String::new()
    } else {
        right
    };
    let right_width = UnicodeWidthStr::width(right.as_str());

    let gap = total_space
        .saturating_sub(left_width + accent_width + right_width)
        .max(1);

    let mut spans = left_spans;
    spans.push(Span::styled(
        " ".repeat(gap),
        Style::default().fg(theme::STATUS_FG).bg(theme::STATUS_BG),
    ));
    let accent_color = if app.streaming {
        theme::STATUS_ACCENT_STREAMING
    } else {
        theme::STATUS_ACCENT_IDLE
    };
    spans.push(Span::styled(
        accent_text,
        Style::default().fg(accent_color).bg(theme::STATUS_BG),
    ));
    spans.push(Span::styled(
        right,
        Style::default()
            .fg(theme::TEXT_SECONDARY)
            .bg(theme::STATUS_BG),
    ));

    // Clear residual characters from previous frame before rendering.
    frame.render_widget(Clear, area);

    let paragraph = Paragraph::new(Line::from(spans));
    frame.render_widget(paragraph, area);
}

/// Formats a number with a human-readable suffix (e.g. "2.5k", "1.2K", "3.0M").
fn format_human(n: usize, suffix_lower: &str, suffix_upper: &str) -> String {
    if n >= 1_000_000 {
        format!("{:.1}{suffix_upper}", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}{suffix_lower}", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Render one coherent run. Missing usage stays visible alongside known tokens.
pub(super) fn format_run_metrics(metrics: &loomis_core::RunSnapshot) -> String {
    if metrics.state != loomis_core::RunState::Idle {
        let usage = metrics.totals();
        let tokens = format_human(usage.total as usize, "K", "M");
        let missing = if usage.missing > 0 { "+?" } else { "" };
        let retries = if metrics.retries > 1 {
            format!(" (+{} retries)", metrics.retries)
        } else if metrics.retries > 0 {
            format!(" (+{} retry)", metrics.retries)
        } else {
            String::new()
        };
        let tools = if metrics.tool_calls == 1 {
            "tool"
        } else {
            "tools"
        };
        let denied = if metrics.tool_rejections > 0 {
            format!(" ({} denied)", metrics.tool_rejections)
        } else {
            String::new()
        };
        format!(
            "#{} · {} LLM{retries} · {} {tools}{denied} · {tokens}{missing} tok | ",
            metrics.steps, metrics.llm_calls, metrics.tool_calls
        )
    } else {
        String::new()
    }
}

/// Builds the left spans, accent text, and right hint of the status bar.
fn build_status_content(app: &App) -> (Vec<Span<'static>>, String, String) {
    let base = Style::default().fg(theme::STATUS_FG).bg(theme::STATUS_BG);
    let msgs = app.messages.len();

    let mut left_spans: Vec<Span<'static>> = vec![Span::styled(" ", base)];

    // Plan-mode badge — bold amber so the restrictive mode is hard to miss
    // (Nielsen #1: visibility of system status).
    if app.plan_mode.active.load(Ordering::SeqCst) {
        left_spans.push(Span::styled(
            " PLAN ",
            Style::default()
                .fg(theme::WARNING)
                .bg(theme::STATUS_BG)
                .add_modifier(Modifier::BOLD),
        ));
        left_spans.push(Span::styled("| ", base));
    }

    // Build todo progress snippet
    let todo_part = {
        let todos = app.todos.read().ok();
        todos
            .filter(|t| !t.is_empty())
            .map(|todos| {
                let total = todos.len();
                let done = todos.iter().filter(|t| t.status == "completed").count();
                let in_progress = todos
                    .iter()
                    .find(|t| t.status == "in_progress")
                    .map(|t| t.active_form.as_str());
                match in_progress {
                    Some(active) => format!("☐ {done}/{total} · ✍ {active} | "),
                    None => format!("☐ {done}/{total} | "),
                }
            })
            .unwrap_or_default()
    };

    let trace_part = format_run_metrics(&app.run_metrics.snapshot());

    let model = truncate_to_width(&app.model, 20);
    left_spans.push(Span::styled(
        format!("{todo_part}{trace_part}{model} | {msgs} msgs "),
        base,
    ));

    // Accent: animated spinner + elapsed seconds while the agent runs —
    // the primary "system is working" signal (Nielsen #1).
    let accent = if app.streaming {
        let frame = theme::SPINNER_FRAMES[app.spinner_frame % theme::SPINNER_FRAMES.len()];
        let elapsed = app
            .run_started_at
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        format!(" {frame} thinking… {elapsed}s ")
    } else {
        String::new()
    };

    // Right: context-sensitive key hints (Nielsen #6: recognition rather
    // than recall) — the bindings that matter in the current state.
    let right = if app.has_pending_intervene() {
        " ↑↓ nav · Enter select · Esc cancel  ".to_string()
    } else if app.finishing {
        "Esc cancel · Draft preserved  ".to_string()
    } else if app.streaming {
        format!(
            "Esc cancel · Enter inject{}  ",
            if app.scroll_offset > 0 {
                format!(" · ↑{}", app.scroll_offset)
            } else {
                String::new()
            }
        )
    } else if app.scroll_offset > 0 {
        format!("↑{} scrolled · PgDn bottom  ", app.scroll_offset)
    } else {
        " Enter send · ↑ hist · / cmds · ? help  ".to_string()
    };

    (left_spans, accent, right)
}
