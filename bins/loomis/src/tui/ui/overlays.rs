//! Paint modal pickers and keyboard help above the conversation.
use crate::tui::theme;
use crate::tui::{
    keyboard::{cancel_shortcut_label, copy_shortcut_label},
    messages::{SLASH_COMMANDS, SlashCompletionState, ThreadPicker},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, Paragraph},
};
/// Draws a centered popup overlay for selecting a saved conversation thread.
///
/// The overlay covers ~70% width and is vertically centered. The selected
/// thread is highlighted in cyan; others are dimmed.
pub(super) fn draw_thread_picker(frame: &mut Frame, area: Rect, picker: &ThreadPicker) {
    let threads = &picker.threads;
    let selected = picker.selected;

    let popup_width = (area.width as f32 * 0.7) as u16;
    let popup_height = (threads.len() + 4).min(14) as u16;

    let popup_x = area.x + (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = area.y + (area.height.saturating_sub(popup_height)) / 2;

    let popup_rect = Rect {
        x: popup_x,
        y: popup_y,
        width: popup_width,
        height: popup_height,
    };

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Resume Conversation ")
        .border_style(Style::default().fg(theme::ACCENT))
        .style(Style::default().bg(theme::OVERLAY_BG));

    let inner = block.inner(popup_rect);

    // Build lines for each thread
    let mut lines: Vec<Line<'_>> = Vec::new();

    for (i, t) in threads.iter().enumerate() {
        let is_selected = i == selected;

        let marker = if is_selected { " ▶ " } else { "   " };
        let info = format!("{}  {}", t.title.as_deref().unwrap_or("Untitled"), t.id);
        let style = if is_selected {
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::TEXT_SECONDARY)
        };

        lines.push(Line::from(vec![
            Span::styled(marker, style),
            Span::styled(info, style),
        ]));
    }

    // Add a blank spacer line before the footer
    while lines.len() < inner.height.saturating_sub(1) as usize {
        lines.push(Line::from(""));
    }

    // Footer
    let footer = Line::from(Span::styled(
        " ↑↓ navigate   Enter select   Esc cancel ",
        Style::default()
            .fg(theme::TEXT_SECONDARY)
            .add_modifier(Modifier::DIM),
    ));
    lines.push(footer);

    let paragraph = Paragraph::new(Text::from(lines)).block(block);
    frame.render_widget(paragraph, popup_rect);
}

// ── Slash Completion Popup ──────────────────────────────────────────────────────

/// Draws the slash-command completion popup directly above the input area
/// (Nielsen #6: recognition rather than recall). Covers the bottom rows of
/// the chat area — standard popup behavior, same as the thread picker.
pub(super) fn draw_slash_completion(
    frame: &mut Frame,
    input_area: Rect,
    sc: &SlashCompletionState,
) {
    let max_visible = sc.matches.len().min(8);
    let popup_height = (max_visible + 2) as u16; // + top/bottom border
    let popup_rect = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(popup_height),
        width: input_area.width.min(60),
        height: popup_height,
    };

    frame.render_widget(Clear, popup_rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Commands — Tab accept · Enter run · Esc dismiss ")
        .border_style(Style::default().fg(theme::ACCENT))
        .style(Style::default().bg(theme::OVERLAY_BG));

    // Slide the visible window so the selected item is always in view.
    let start = if sc.selected < max_visible {
        0
    } else {
        (sc.selected + 1)
            .saturating_sub(max_visible)
            .min(sc.matches.len().saturating_sub(max_visible))
    };

    let lines: Vec<Line<'_>> = sc
        .matches
        .iter()
        .skip(start)
        .take(max_visible)
        .enumerate()
        .map(|(i, cmd)| {
            let is_selected = i + start == sc.selected;
            let (marker, style) = if is_selected {
                (
                    theme::ICON_SELECTED,
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                ("  ", Style::default().fg(theme::TEXT_SECONDARY))
            };
            Line::from(vec![
                Span::styled(marker, style),
                Span::styled(format!("{:<14}", cmd.usage), style),
                Span::styled(
                    cmd.desc,
                    Style::default()
                        .fg(theme::TEXT_DIM)
                        .add_modifier(Modifier::DIM),
                ),
            ])
        })
        .collect();

    let paragraph = Paragraph::new(Text::from(lines)).block(block);
    frame.render_widget(paragraph, popup_rect);
}

// ── Help Overlay ────────────────────────────────────────────────────────────────

/// Draws a centered help overlay with all commands, key bindings, and shell
/// prefixes (Nielsen #10: help and documentation). Dismissed by any key.
pub(super) fn draw_help_overlay(frame: &mut Frame, area: Rect) {
    let popup_width = ((area.width as f32 * 0.75) as u16).min(76);
    let popup_height = area.height.saturating_sub(4).min(32);
    let popup_rect = Rect {
        x: area.x + area.width.saturating_sub(popup_width) / 2,
        y: area.y + area.height.saturating_sub(popup_height) / 2,
        width: popup_width,
        height: popup_height,
    };

    frame.render_widget(Clear, popup_rect);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Help — press any key to close ")
        .border_style(Style::default().fg(theme::ACCENT))
        .style(Style::default().bg(theme::OVERLAY_BG));

    let section = |title: &str| {
        Line::from(Span::styled(
            title.to_string(),
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        ))
    };
    let text = Style::default().fg(theme::TEXT_DIM);
    let dim = theme::hint_style();

    let mut lines: Vec<Line<'static>> = vec![section("Commands")];
    for cmd in SLASH_COMMANDS {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<16}", cmd.usage), text),
            Span::styled(cmd.desc, dim),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(section("Keys"));
    for (k, d) in [
        ("Enter", "send · inject hint while running"),
        ("Shift+Enter", "insert newline"),
        ("Tab / Right", "accept slash completion"),
        ("Up / Down", "input history · completion nav"),
        ("PgUp / PgDn", "scroll chat · mouse wheel works too"),
        ("Esc", "cancel generation · close popup · clear selection"),
        // The copy key is OS-native (Cmd+C on macOS, Ctrl+C elsewhere);
        // on non-macOS one key both copies and cancels.
        (
            copy_shortcut_label(),
            if cfg!(target_os = "macos") {
                "copy selected text"
            } else {
                "copy selection · cancel generation"
            },
        ),
        ("Ctrl+D", "exit (empty input) · delete char forward"),
        ("Ctrl+R", "retry the last submission after a failure"),
        ("? / F1", "toggle this help"),
    ] {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<16}", k), text),
            Span::styled(d, dim),
        ]));
    }

    // On macOS the copy key (Cmd+C) and the cancel key (Ctrl+C) are
    // distinct — the entry above covers copy, so cancel gets its own line.
    if cfg!(target_os = "macos") {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<16}", cancel_shortcut_label()), text),
            Span::styled("cancel generation", dim),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(section("Shell"));
    for (k, d) in [
        ("!<cmd>", "run a shell command, share output with the agent"),
        ("!!text", "send a literal message starting with !"),
    ] {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<16}", k), text),
            Span::styled(d, dim),
        ]));
    }

    let paragraph = Paragraph::new(Text::from(lines)).block(block);
    frame.render_widget(paragraph, popup_rect);
}
