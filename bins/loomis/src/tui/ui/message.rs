//! Convert a single chat item into styled lines. Invalid tool arguments
//! fall back to the tool name without interrupting the frame.
use super::width::truncate_to_width;
use crate::tui::{
    markdown::render_markdown,
    messages::{AssistantStatus, ChatMessage, ToolCallState},
    theme, welcome,
};
use loomis_core::CallOrigin;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

/// Converts one [`ChatMessage`] into styled ratatui [`Line`]s.
///
/// Each message gets a dim timestamp prefix on its first line. Tool calls
/// show the tool name prominently with args/output on a separate dim line.
pub(super) fn message_to_lines<'a>(
    msg: &'a ChatMessage,
    area_width: u16,
    intervene_selection: Option<usize>,
    spinner_frame: usize,
    subagent_names: &HashSet<String>,
) -> Vec<Line<'a>> {
    // ── Timestamp style (shared across all variants) ───────────────
    let ts_style = theme::ts_style();

    match msg {
        ChatMessage::User { content, timestamp } => {
            let mut lines = Vec::new();
            let content_lines: Vec<&str> = content.lines().collect();
            for (i, line) in content_lines.iter().enumerate() {
                if i == 0 {
                    lines.push(Line::from(vec![
                        Span::styled(format!("{timestamp} "), ts_style),
                        Span::styled(
                            theme::ICON_USER,
                            Style::default()
                                .fg(theme::ACCENT)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(*line, Style::default().fg(theme::TEXT_PRIMARY)),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::raw("       "), // align with timestamp + "> "
                        Span::styled(*line, Style::default().fg(theme::TEXT_PRIMARY)),
                    ]));
                }
            }
            lines
        }

        ChatMessage::Assistant {
            content,
            timestamp,
            status,
        } => {
            let mut lines = render_markdown(content, area_width);
            if *status == AssistantStatus::Interrupted {
                lines.insert(
                    0,
                    Line::styled(
                        "Assistant [Interrupted]",
                        Style::default().fg(theme::WARNING).bold(),
                    ),
                );
            }
            // Prepend timestamp to the first rendered line
            if let Some(first) = lines.first_mut() {
                first
                    .spans
                    .insert(0, Span::styled(format!("{timestamp} "), ts_style));
            }
            lines
        }

        ChatMessage::Reasoning { content, timestamp } => {
            let reasoning_style = Style::default()
                .fg(theme::WARNING)
                .add_modifier(Modifier::DIM)
                .add_modifier(Modifier::ITALIC);
            let content_lines: Vec<&str> = content.lines().collect();
            content_lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    if i == 0 {
                        Line::from(vec![
                            Span::styled(format!("{timestamp} "), ts_style),
                            Span::styled(*line, reasoning_style),
                        ])
                    } else {
                        Line::from(Span::styled(*line, reasoning_style))
                    }
                })
                .collect()
        }

        ChatMessage::ToolCall {
            name,
            args,
            state,
            origin,
            progress_lines,
            timestamp,
            ..
        } => {
            let user_shell = matches!(origin, CallOrigin::User);
            match state {
                ToolCallState::Running => {
                    let mut lines = if user_shell {
                        vec![
                            shell_header(timestamp, args),
                            detail_line("Running…", theme::WARNING),
                        ]
                    } else {
                        let spinner =
                            theme::SPINNER_FRAMES[spinner_frame % theme::SPINNER_FRAMES.len()];
                        let mut header =
                            tool_header(timestamp, format!("{spinner} "), name, theme::WARNING);
                        if let Some(resource) = tool_resource_summary(name, args, subagent_names) {
                            header.spans.push(Span::raw(" "));
                            header.spans.push(Span::styled(
                                resource,
                                Style::default().fg(theme::TEXT_PRIMARY).dim(),
                            ));
                        }
                        header.spans.push(Span::raw(" "));
                        header.spans.push(Span::styled("(running…)", ts_style));
                        vec![header]
                    };
                    let columns = usize::from(area_width.saturating_sub(8));
                    lines.extend(progress_lines.iter().map(|message| {
                        let first = message.lines().next().unwrap_or(message);
                        detail_line(truncate_to_width(first, columns), theme::WARNING)
                    }));
                    lines
                }
                ToolCallState::Complete(output) if user_shell => {
                    // Local commands retain the full output, including separate lines.
                    let mut lines = vec![shell_header(timestamp, args)];
                    lines.extend(
                        output
                            .lines()
                            .map(|line| detail_line(line, theme::TEXT_OUTPUT)),
                    );
                    lines
                }
                ToolCallState::Complete(output) => tool_result(
                    timestamp,
                    name,
                    theme::ICON_SUCCESS,
                    theme::SUCCESS,
                    output,
                    theme::TEXT_OUTPUT,
                    area_width,
                ),
                ToolCallState::Rejected(reason) => tool_result(
                    timestamp,
                    name,
                    theme::ICON_REJECTED,
                    theme::WARNING,
                    reason,
                    theme::WARNING,
                    area_width,
                ),
                ToolCallState::Error(error) => tool_result(
                    timestamp,
                    name,
                    theme::ICON_ERROR,
                    theme::ERROR,
                    error,
                    theme::ERROR,
                    area_width,
                ),
            }
        }
        ChatMessage::System { content, timestamp } => {
            let content_lines: Vec<&str> = content.lines().collect();
            content_lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let prefix = if i == 0 {
                        vec![
                            Span::styled(format!("{timestamp} "), ts_style),
                            Span::styled(
                                theme::ICON_INFO,
                                Style::default()
                                    .fg(theme::INFO)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]
                    } else {
                        vec![Span::raw("       ")]
                    };
                    let mut spans = prefix;
                    spans.push(Span::raw(*line));
                    Line::from(spans)
                })
                .collect()
        }

        ChatMessage::Welcome { model, workspace } => welcome::render(model, workspace, area_width),

        ChatMessage::Intervene {
            title,
            description,
            options,
            responded,
            chosen,
            custom_text,
            timestamp,
            ..
        } => {
            let mut lines = Vec::new();
            if *responded {
                let summary = if let Some(idx) = chosen {
                    let label = options
                        .get(*idx)
                        .map(|option| option.label())
                        .unwrap_or("?");
                    if let Some(text) = custom_text {
                        format!("{label}: {text}")
                    } else {
                        label.to_string()
                    }
                } else {
                    "Cancelled".to_string()
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("{timestamp} "), ts_style),
                    Span::styled(
                        theme::ICON_SUCCESS,
                        Style::default()
                            .fg(theme::SUCCESS)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(title.as_str(), Style::default().fg(theme::WARNING)),
                    Span::raw(" "),
                    Span::styled(summary, Style::default().fg(theme::TEXT_PRIMARY)),
                ]));
            } else {
                // Title
                lines.push(Line::from(vec![
                    Span::styled(format!("{timestamp} "), ts_style),
                    Span::styled(
                        theme::ICON_INTERVENTION,
                        Style::default()
                            .fg(theme::WARNING)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        title.as_str(),
                        Style::default()
                            .fg(theme::WARNING)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
                // Description — rendered as markdown so plan content
                // (headings, lists, code blocks, tables) displays
                // formatted instead of as raw markdown strings.
                let desc_width = area_width.saturating_sub(7); // account for indent
                let desc_lines = render_markdown(description, desc_width);
                for mut line in desc_lines {
                    line.spans.insert(0, Span::raw("       "));
                    lines.push(line);
                }
                // Options — each on its own line, highlighted when selected.
                for (i, opt) in options.iter().enumerate() {
                    let is_selected = intervene_selection == Some(i);
                    let (prefix, style) = if is_selected {
                        (
                            "  ▶ ",
                            Style::default()
                                .fg(theme::WARNING)
                                .add_modifier(Modifier::BOLD),
                        )
                    } else {
                        (
                            "    ",
                            Style::default()
                                .fg(theme::TEXT_SECONDARY)
                                .add_modifier(Modifier::DIM),
                        )
                    };
                    lines.push(Line::from(vec![
                        Span::raw("       "),
                        Span::styled(format!("{prefix}{}", opt.label()), style),
                    ]));
                }
            }
            lines
        }

        ChatMessage::Error { content, timestamp } => {
            let error_style = Style::default()
                .fg(theme::ERROR)
                .add_modifier(Modifier::BOLD);
            let content_lines: Vec<&str> = content.lines().collect();
            content_lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    if i == 0 {
                        Line::from(vec![
                            Span::styled(format!("{timestamp} "), ts_style),
                            Span::styled(*line, error_style),
                        ])
                    } else {
                        Line::from(Span::styled(*line, error_style))
                    }
                })
                .collect()
        }
    }
}

/// Align tool output beneath its header while borrowing unmodified text.
fn detail_line<'a>(text: impl Into<std::borrow::Cow<'a, str>>, color: Color) -> Line<'a> {
    Line::from(vec![
        Span::raw("       "),
        Span::styled(text, Style::default().fg(color).dim()),
    ])
}

/// Show a literal user command alongside its shell prompt.
fn shell_header<'a>(timestamp: &str, command: &'a str) -> Line<'a> {
    let style = Style::default().fg(theme::SUCCESS);
    Line::from(vec![
        Span::styled(format!("{timestamp} "), theme::ts_style()),
        Span::styled(theme::ICON_SHELL, style.bold()),
        Span::styled(command, style),
    ])
}

/// Style the status icon and tool name together, keeping the timestamp dim.
fn tool_header<'a>(
    timestamp: &str,
    icon: impl Into<std::borrow::Cow<'a, str>>,
    name: &'a str,
    color: Color,
) -> Line<'a> {
    let style = Style::default().fg(color).bold();
    Line::from(vec![
        Span::styled(format!("{timestamp} "), theme::ts_style()),
        Span::styled(icon, style),
        Span::styled(name, style),
    ])
}

/// Render a terminal tool outcome with an optional single-line preview.
fn tool_result<'a>(
    timestamp: &str,
    name: &'a str,
    icon: &'static str,
    color: Color,
    output: &str,
    output_color: Color,
    width: u16,
) -> Vec<Line<'a>> {
    let mut lines = vec![tool_header(timestamp, icon, name, color)];
    if !output.is_empty() {
        lines.push(detail_line(truncate_output(output, width), output_color));
    }
    lines
}

/// Truncates tool output for compact inline display,
/// using terminal display width so CJK characters are counted correctly.
fn truncate_output(output: &str, width: u16) -> String {
    let max = (width as usize).saturating_sub(14).max(20);
    let one_line = output.replace('\n', " ");
    let display_width = UnicodeWidthStr::width(one_line.as_str());
    if display_width <= max {
        one_line
    } else {
        truncate_to_width(&one_line, max)
    }
}

/// Extracts a short primary-resource summary from tool JSON arguments for
/// inline display alongside the tool name during the Running state.
///
/// Returns `None` when args are empty, parse fails, or the tool name is
/// unrecognised — the caller falls back to the current format.
///
/// `subagent_names` holds the registered subagent tool names (definition
/// names) — any of them renders its `description` argument.
pub(super) fn tool_resource_summary(
    name: &str,
    args_json: &str,
    subagent_names: &HashSet<String>,
) -> Option<String> {
    if args_json.is_empty() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(args_json).ok()?;
    let obj = value.as_object()?;

    let raw = match name {
        // File-path tools
        "read" | "write" | "edit" => obj.get("file_path")?.as_str()?.to_string(),

        // Pattern tools
        "glob" | "grep" => obj.get("pattern")?.as_str()?.to_string(),

        // Shell
        "shell" => obj.get("command")?.as_str()?.to_string(),

        // LS: path is optional — show "root" when absent or null
        "ls" => match obj.get("path") {
            Some(v) if !v.is_null() => v.as_str()?.to_string(),
            _ => "root".to_string(),
        },

        // Question tools
        "ask_user_question" | "ask_user" => obj.get("question")?.as_str()?.to_string(),

        // Calculator
        "calculator" => obj.get("expression")?.as_str()?.to_string(),

        // Todo: show item count
        "todo" => {
            let count = obj.get("todos")?.as_array()?.len();
            return Some(format!("{} items", count));
        }

        // Echo
        "echo" => obj.get("text")?.as_str()?.to_string(),

        // Subagent tools (definition-named) — show the task description.
        _ if subagent_names.contains(name) => obj.get("description")?.as_str()?.to_string(),

        // Unknown tool — no summary
        _ => return None,
    };

    // Truncate very long values to ~40 display columns with "…" suffix
    const MAX_SUMMARY_WIDTH: usize = 40;
    let display_width = UnicodeWidthStr::width(raw.as_str());
    if display_width > MAX_SUMMARY_WIDTH {
        Some(truncate_to_width(&raw, MAX_SUMMARY_WIDTH))
    } else {
        Some(raw)
    }
}
