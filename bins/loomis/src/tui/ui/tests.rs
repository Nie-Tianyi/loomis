//! Check presentation at mixed terminal widths and runtime states.
use super::{
    chat::estimate_lines,
    editor::{build_input_lines, input_metrics},
    message::{message_to_lines, tool_resource_summary},
    status::format_run_metrics,
    width::{split_at_display_width, wrap_to_width},
};
use crate::tui::messages::{AssistantStatus, ChatMessage};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;
/// A title or model name should show an ellipsis only when text was omitted.
#[test]
fn truncation_respects_exact_fits_and_empty_columns() {
    use super::width::truncate_to_width;
    assert_eq!(truncate_to_width("Loomis", 20), "Loomis");
    assert_eq!(truncate_to_width("中文", 4), "中文");
    assert_eq!(truncate_to_width("中文", 3), "中…");
    assert_eq!(truncate_to_width("中", 0), "");
}

/// A switch clears the status. Retries and denials have distinct counts.
#[test]
fn status_distinguishes_retries_rejections_and_unknown_usage() {
    let mut snapshot = loomis_core::RunSnapshot::default();
    assert_eq!(format_run_metrics(&snapshot), "");
    snapshot.state = loomis_core::RunState::Succeeded;
    snapshot.steps = 2;
    snapshot.llm_calls = 2;
    snapshot.retries = 1;
    snapshot.tool_calls = 1;
    snapshot.tool_rejections = 2;
    snapshot.direct.total = 5;
    snapshot.children.total = 3;
    snapshot.auxiliary.missing = 1;
    assert_eq!(
        format_run_metrics(&snapshot),
        "#2 · 2 LLM (+1 retry) · 1 tool (2 denied) · 8+? tok | "
    );
}

fn ts() -> String {
    "00:00:00".into()
}

#[test]
fn interrupted_answer_keeps_text_and_warning() {
    let msg = ChatMessage::Assistant {
        status: AssistantStatus::Interrupted,
        content: "partial".into(),
        timestamp: ts(),
    };
    let lines = message_to_lines(&msg, 80, None, 0, &HashSet::new());
    assert!(lines[0].to_string().contains("[Interrupted]"));
    assert!(
        lines
            .iter()
            .any(|line| line.to_string().contains("partial")),
        "{lines:?}"
    );
    assert_eq!(estimate_lines(&msg, 80), 2);
}

#[test]
fn test_estimate_lines_empty() {
    let msg = ChatMessage::Assistant {
        status: AssistantStatus::Completed,
        content: String::new(),
        timestamp: ts(),
    };
    assert_eq!(estimate_lines(&msg, 80), 1); // at least 1
}

#[test]
fn test_estimate_lines_short() {
    let msg = ChatMessage::User {
        content: "hi".into(),
        timestamp: ts(),
    };
    assert_eq!(estimate_lines(&msg, 80), 1);
}

#[test]
fn test_estimate_lines_newlines() {
    let msg = ChatMessage::Assistant {
        status: AssistantStatus::Completed,
        content: "line1\nline2\nline3".into(),
        timestamp: ts(),
    };
    assert_eq!(estimate_lines(&msg, 80), 3);
}

#[test]
fn test_estimate_lines_wrapping() {
    let msg = ChatMessage::Assistant {
        status: AssistantStatus::Completed,
        content: "a".repeat(200),
        timestamp: ts(),
    };
    // 200 chars at width 80 → ceil(200/80) = 3
    assert_eq!(estimate_lines(&msg, 80), 3);
}

#[test]
fn test_cjk_estimate_lines() {
    // Chinese characters are 2 columns wide but 3 bytes each in UTF-8.
    // 10 Chinese chars = 30 bytes but 20 columns wide.
    let msg = ChatMessage::Assistant {
        status: AssistantStatus::Completed,
        content: "你好世界你好世界你好世界你好世界你好世界".into(), // 20 chars, 60 bytes, 40 cols
        timestamp: ts(),
    };
    // 40 columns at width 80 → 1 line (was 60/80=1 with byte length, same in this case)
    assert_eq!(estimate_lines(&msg, 80), 1);

    // Now test narrow width: 40 cols at width 30 → ceil(40/30) = 2
    assert_eq!(estimate_lines(&msg, 30), 2);
}

// ── input_metrics / build_input_lines tests ─────────────────

#[test]
fn test_input_metrics_empty() {
    let m = input_metrics("", 0, 80);
    assert_eq!(m.rows, 1);
    assert_eq!(m.cursor_row, 0);
    assert_eq!(m.cursor_col, 2); // after the "> " prefix
}

#[test]
fn test_input_metrics_single_line() {
    let m = input_metrics("hello", 5, 80);
    assert_eq!(m.rows, 1);
    assert_eq!(m.cursor_row, 0);
    assert_eq!(m.cursor_col, 7); // 2 prefix + 5 text
}

#[test]
fn test_input_metrics_wrapped() {
    // width 10 → first chunk 8 (prefix leaves 8), continuation 10.
    let text = "0123456789abc"; // 13 wide → 2 rows
    let m = input_metrics(text, text.len(), 10);
    assert_eq!(m.rows, 2);
    assert_eq!(m.cursor_row, 1);
    assert_eq!(m.cursor_col, 5); // "89abc" is 5 wide, no prefix on row 1

    // Cursor exactly at the first-chunk boundary (byte 8) — the block
    // cursor covers '8', the first char of the continuation row.
    let m = input_metrics(text, 8, 10);
    assert_eq!(m.cursor_row, 1);
    assert_eq!(m.cursor_col, 0);

    // One char past the boundary → row 1, column 1.
    let m = input_metrics(text, 9, 10);
    assert_eq!(m.cursor_row, 1);
    assert_eq!(m.cursor_col, 1);
}

#[test]
fn test_input_metrics_multi_line() {
    let m = input_metrics("ab\ncd", 5, 80);
    assert_eq!(m.rows, 2);
    assert_eq!(m.cursor_row, 1);
    assert_eq!(m.cursor_col, 4); // 2 prefix + "cd"

    // Cursor on the first line.
    let m = input_metrics("ab\ncd", 1, 80);
    assert_eq!(m.cursor_row, 0);
    assert_eq!(m.cursor_col, 3);
}

#[test]
fn test_input_metrics_trailing_newline() {
    // "a\n" = line "a" + empty line — the cursor at the end sits on the
    // empty second row.
    let m = input_metrics("a\n", 2, 80);
    assert_eq!(m.rows, 2);
    assert_eq!(m.cursor_row, 1);
    assert_eq!(m.cursor_col, 2);
}

#[test]
fn test_input_metrics_cjk() {
    // 你好世界 = 8 display cols; width 4 → first chunk 2 → "你" | "好世" | "界".
    let text = "你好世界";
    let m = input_metrics(text, text.len(), 4);
    assert_eq!(m.rows, 3);
    assert_eq!(m.cursor_row, 2);
    assert_eq!(m.cursor_col, 2); // "界" is 2 wide, no prefix on row 2
}

#[test]
fn test_build_input_lines_matches_metrics() {
    // Rendering must produce exactly as many rows as input_metrics counts.
    let cases = [
        ("", 0usize, 80u16),
        ("hello", 5, 80),
        ("0123456789abc", 13, 10),
        ("0123456789abc", 8, 10),
        ("0123456789abc", 9, 10),
        ("0123456789abcdef", 3, 10), // cursor in first chunk of a 2-chunk line
        ("ab\ncd", 5, 80),
        ("a\n", 2, 80),
        ("你好世界", 12, 4),
    ];
    for (text, cursor, width) in cases {
        let m = input_metrics(text, cursor, width);
        let lines = build_input_lines(text, width);
        assert_eq!(lines.len(), m.rows, "rows mismatch for {text:?}");
        // Every row fits the width (prefix row: 2 + text ≤ width).
        for (i, line) in lines.iter().enumerate() {
            let total: usize = line
                .spans
                .iter()
                .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(
                total <= width as usize,
                "row {i} too wide: {total} > {width}"
            );
        }
    }
}

/// A wide glyph that cannot fit at the right edge moves intact to the
/// continuation row. The next logical line gets its own prompt.
#[test]
fn mixed_input_wraps_without_extra_cursor_cells() {
    let rows = build_input_lines("a中b文c\n", 7);
    let text: Vec<_> = rows.iter().map(ToString::to_string).collect();
    assert_eq!(text, ["> a中b", "文c", "> "]);
    let cursor = input_metrics("a中b文c\n", "a中b".len(), 7);
    assert_eq!((cursor.cursor_row, cursor.cursor_col), (1, 0));
}

#[test]
fn test_input_metrics_cjk_cursor_col_with_prefix() {
    // `cursor_col` includes the 2-col prompt prefix on row 0; the
    // hardware cursor formula adds only the 1-col border on top.
    let m = input_metrics("你好", "你好".len(), 80);
    assert_eq!(m.rows, 1);
    assert_eq!(m.cursor_row, 0);
    assert_eq!(m.cursor_col, 2 + 4); // 2 prefix + 4 CJK display cols

    // Cursor after "你" (2 display cols): 2 prefix + 2 = 4.
    let m = input_metrics("你好", "你".len(), 80);
    assert_eq!(m.cursor_col, 2 + 2);
}

#[test]
fn test_split_at_display_width_empty() {
    assert_eq!(split_at_display_width("", 80), ("", ""));
}

#[test]
fn test_split_at_display_width_fits() {
    let (before, after) = split_at_display_width("hello", 80);
    assert_eq!(before, "hello");
    assert_eq!(after, "");
}

#[test]
fn test_split_at_display_width_exact() {
    // "abcde" is 5 chars, each 1 column
    let (before, after) = split_at_display_width("abcde", 5);
    assert_eq!(before, "abcde");
    assert_eq!(after, "");
}

#[test]
fn test_split_at_display_width_overflow() {
    // 10 chars at width 5 → first 5 then remaining 5
    let (before, after) = split_at_display_width("abcdefghij", 5);
    assert_eq!(before, "abcde");
    assert_eq!(after, "fghij");
}

#[test]
fn test_split_at_display_width_cjk() {
    // Chinese chars are 2 columns each
    let (before, after) = split_at_display_width("你好世界", 4);
    assert_eq!(before, "你好"); // 4 columns
    assert_eq!(after, "世界"); // 4 columns
}

#[test]
fn test_split_at_display_width_narrow() {
    // Force at least one char even if it doesn't fit
    let (before, after) = split_at_display_width("hello", 1);
    assert_eq!(before, "h");
    assert_eq!(after, "ello");
}

#[test]
fn test_wrap_to_width_no_wrap_needed() {
    let lines = vec![Line::from(Span::raw("short"))];
    let wrapped = wrap_to_width(lines, 80);
    assert_eq!(wrapped.len(), 1);
}

#[test]
fn test_wrap_to_width_wraps_long_line() {
    // 20 chars at width 5 → 4 lines of 5 chars each
    let lines = vec![Line::from(Span::raw("abcdefghijklmnopqrst"))];
    let wrapped = wrap_to_width(lines, 5);
    assert_eq!(wrapped.len(), 4);
    assert_eq!(wrapped[0].spans[0].content, "abcde");
    assert_eq!(wrapped[1].spans[0].content, "fghij");
    assert_eq!(wrapped[2].spans[0].content, "klmno");
    assert_eq!(wrapped[3].spans[0].content, "pqrst");
}

#[test]
fn test_wrap_to_width_cjk() {
    // 6 Chinese chars = 12 columns. At width 4 → 3 lines of 2 chars each.
    let lines = vec![Line::from(Span::raw("你好世界测试"))];
    let wrapped = wrap_to_width(lines, 4);
    assert_eq!(wrapped.len(), 3);
    // Each Chinese char is 2 columns, so 2 chars = 4 columns per line
    assert_eq!(wrapped[0].spans[0].content, "你好");
    assert_eq!(wrapped[1].spans[0].content, "世界");
    assert_eq!(wrapped[2].spans[0].content, "测试");
}

#[test]
fn test_wrap_to_width_mixed_lines() {
    let lines = vec![
        Line::from(Span::raw("short")),
        Line::from(Span::raw("abcdefghij")), // 10 chars
    ];
    let wrapped = wrap_to_width(lines, 5);
    // "short" fits, "abcdefghij" → 2 lines
    assert_eq!(wrapped.len(), 3);
}

#[test]
fn test_wrap_to_width_span_after_indent_wider_than_max() {
    // AskUserQuestion option: indent span + option text wider than max_w.
    // The option span must be split, not overflow the boundary.
    let lines = vec![Line::from(vec![
        Span::raw("       "),                             // 7-char indent
        Span::styled("  ▶ abcdefghij", Style::default()), // 14 chars total
    ])];
    let wrapped = wrap_to_width(lines, 8);
    // indent fits on its own line; option split across 2 lines
    assert_eq!(wrapped.len(), 3);
    assert_eq!(wrapped[0].spans[0].content, "       ");
    assert_eq!(wrapped[1].spans[0].content, "  ▶ abcd");
    assert_eq!(wrapped[2].spans[0].content, "efghij");
    // no wrapped line exceeds max_w
    for line in &wrapped {
        let w: usize = line
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        assert!(w <= 8);
    }
}

// ── tool_resource_summary tests ──────────────────────────────

/// Call [`tool_resource_summary`] with no subagents registered — the
/// fixed-tool tests don't care about subagent names.
fn summary(name: &str, args_json: &str) -> Option<String> {
    tool_resource_summary(name, args_json, &HashSet::new())
}

#[test]
fn test_tool_resource_summary_read() {
    assert_eq!(
        summary("read", r#"{"file_path": "src/main.rs"}"#),
        Some("src/main.rs".into())
    );
}

#[test]
fn test_tool_resource_summary_shell() {
    assert_eq!(
        summary("shell", r#"{"command": "cargo build", "timeout_secs": 60}"#),
        Some("cargo build".into())
    );
}

#[test]
fn test_tool_resource_summary_grep() {
    assert_eq!(
        summary(
            "grep",
            r#"{"pattern": "fn main", "path_glob": "src/**/*.rs"}"#
        ),
        Some("fn main".into())
    );
}

#[test]
fn test_tool_resource_summary_ls_with_path() {
    assert_eq!(summary("ls", r#"{"path": "src/"}"#), Some("src/".into()));
}

#[test]
fn test_tool_resource_summary_ls_without_path() {
    assert_eq!(summary("ls", r#"{}"#), Some("root".into()));
}

#[test]
fn test_tool_resource_summary_ls_null_path() {
    assert_eq!(summary("ls", r#"{"path": null}"#), Some("root".into()));
}

#[test]
fn test_tool_resource_summary_calculator() {
    assert_eq!(
        summary("calculator", r#"{"expression": "2 + 3 * 4"}"#),
        Some("2 + 3 * 4".into())
    );
}

#[test]
fn test_tool_resource_summary_echo() {
    assert_eq!(
        summary("echo", r#"{"text": "hello world"}"#),
        Some("hello world".into())
    );
}

#[test]
fn test_tool_resource_summary_todo() {
    assert_eq!(
        summary(
            "todo",
            r#"{"todos": [{"content": "a", "status": "pending", "active_form": "A"}]}"#
        ),
        Some("1 items".into())
    );
}

#[test]
fn test_tool_resource_summary_todo_multiple() {
    assert_eq!(
        summary("todo", r#"{"todos": [{}, {}, {}]}"#),
        Some("3 items".into())
    );
}

#[test]
fn test_tool_resource_summary_empty_args() {
    assert_eq!(summary("read", ""), None);
}

#[test]
fn test_tool_resource_summary_malformed_json() {
    assert_eq!(summary("read", "not json"), None);
}

#[test]
fn test_tool_resource_summary_unknown_tool() {
    assert_eq!(summary("unknown_tool", r#"{"x": "y"}"#), None);
}

#[test]
fn test_tool_resource_summary_truncation() {
    let long = "a".repeat(50);
    let json = format!(r#"{{"file_path": "{long}"}}"#);
    let result = summary("read", &json);
    assert!(result.is_some());
    let result = result.unwrap();
    assert!(result.len() < 50);
    assert!(result.ends_with('…'));
}

#[test]
fn test_tool_resource_summary_write() {
    assert_eq!(
        summary(
            "write",
            r##"{"file_path": "output.md", "content": "# Hello"}"##
        ),
        Some("output.md".into())
    );
}

#[test]
fn test_tool_resource_summary_glob() {
    assert_eq!(
        summary("glob", r#"{"pattern": "**/*.rs"}"#),
        Some("**/*.rs".into())
    );
}

#[test]
fn test_tool_resource_summary_subagent() {
    let subagents: HashSet<String> = ["investigator".to_string()].into();
    assert_eq!(
        tool_resource_summary(
            "investigator",
            r#"{"description": "search for bugs", "prompt": "..."}"#,
            &subagents
        ),
        Some("search for bugs".into())
    );
}

#[test]
fn test_tool_resource_summary_unknown_subagent_name() {
    // A name not in the registered set is not treated as a subagent.
    let subagents: HashSet<String> = ["investigator".to_string()].into();
    assert_eq!(
        tool_resource_summary(
            "other_subagent",
            r#"{"description": "x", "prompt": "y"}"#,
            &subagents
        ),
        None
    );
}
