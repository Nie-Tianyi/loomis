//! Loomis tool selection and descriptions for old tool results.
//! The framework owns retention, placeholder formatting and fallback behavior.

use agent_oxide::compact::{DEFAULT_KEEP_RECENT_TOOL_OUTPUTS, MicroCompactHook};
use serde_json::Value;

/// Preserve the context needed to resume coding work after compaction.
pub(crate) const SUMMARY_INSTRUCTIONS: &str = "\
Summarise the conversation in one concise paragraph. Preserve file paths and line ranges, \
shell commands and their outcomes, unfinished tasks and pending requests, decisions and \
their rationale, user preferences, constraints and feedback.";

/// Configure the tools whose old results can be fetched again.
pub(crate) fn micro_compact() -> MicroCompactHook {
    let tools = ["read", "shell", "grep", "glob", "edit", "write", "ls"];
    MicroCompactHook::new(
        DEFAULT_KEEP_RECENT_TOOL_OUTPUTS,
        tools.into_iter().map(String::from).collect(),
    )
    .with_formatter(describe_tool_call)
}

/// Borrow fields from the original JSON. Unknown tools and missing required
/// fields use the framework's generic placeholder.
fn describe_tool_call(name: &str, arguments: &str) -> Option<String> {
    let args: Value = serde_json::from_str(arguments).ok()?;
    let get = |key: &str| args.get(key)?.as_str();
    let description = match name {
        "read" => format!("read {}{}", get("file_path")?, line_range(&args)),
        "shell" => format!(r#"shell "{}""#, snippet(get("command")?)),
        "grep" => {
            let pattern = snippet(get("pattern")?);
            match get("path_glob") {
                Some(path) => format!(r#"grep "{pattern}" in {path}"#),
                None => format!(r#"grep "{pattern}""#),
            }
        }
        "glob" => format!(r#"glob "{}""#, snippet(get("pattern")?)),
        "edit" => {
            let path = get("file_path")?;
            match get("old_content") {
                Some(old) => format!(r#"edit {path}: "{}""#, snippet(old)),
                None => format!("edit {path}"),
            }
        }
        // Written content can be as large as the result being cleared.
        "write" => format!("write {}", get("file_path")?),
        "ls" => format!("ls {}", get("path").unwrap_or("(workspace root)")),
        _ => return None,
    };
    Some(description)
}

/// Convert a one-based offset and optional count to an inclusive range.
fn line_range(args: &Value) -> String {
    let Some(start) = args["offset"].as_u64() else {
        return String::new();
    };
    match args.get("limit") {
        None => format!(":{start}"),
        Some(limit) => match limit.as_u64() {
            Some(count) => format!(":{start}-{}", start.saturating_add(count).saturating_sub(1)),
            None => String::new(),
        },
    }
}

/// Keep at most 60 Unicode characters from a command, pattern or edit fragment.
fn snippet(value: &str) -> String {
    match value.char_indices().nth(60) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each tool retains navigation details without copying written content.
    #[test]
    fn descriptions_preserve_tool_details() {
        for (name, args, expected) in [
            (
                "read",
                r#"{"file_path":"f","offset":10,"limit":50}"#,
                "read f:10-59",
            ),
            ("read", r#"{"file_path":"f","offset":42}"#, "read f:42"),
            ("read", r#"{"file_path":"f"}"#, "read f"),
            ("shell", r#"{"command":"pwd"}"#, r#"shell "pwd""#),
            (
                "grep",
                r#"{"pattern":"p","path_glob":"src"}"#,
                r#"grep "p" in src"#,
            ),
            ("grep", r#"{"pattern":"p"}"#, r#"grep "p""#),
            ("glob", r#"{"pattern":"*.rs"}"#, r#"glob "*.rs""#),
            (
                "edit",
                r#"{"file_path":"f","old_content":"old"}"#,
                r#"edit f: "old""#,
            ),
            ("edit", r#"{"file_path":"f"}"#, "edit f"),
            ("write", r#"{"file_path":"f","content":"omit"}"#, "write f"),
            ("ls", r#"{"path":"src"}"#, "ls src"),
            ("ls", "{}", "ls (workspace root)"),
        ] {
            assert_eq!(
                describe_tool_call(name, args).as_deref(),
                Some(expected),
                "{name}"
            );
        }
    }

    /// Invalid JSON, missing arguments and unrecognized names all request fallback.
    #[test]
    fn incomplete_calls_use_generic_placeholder() {
        assert_eq!(describe_tool_call("read", "invalid"), None);
        assert_eq!(describe_tool_call("read", "{}"), None);
        assert_eq!(describe_tool_call("unknown", "{}"), None);
    }

    /// Truncation counts characters even for multibyte commands.
    #[test]
    fn long_commands_keep_sixty_characters() {
        let command = "字".repeat(60);
        let args = serde_json::json!({"command": format!("{command}!")});
        assert_eq!(
            describe_tool_call("shell", &args.to_string()),
            Some(format!(r#"shell "{command}…""#))
        );
    }
}
