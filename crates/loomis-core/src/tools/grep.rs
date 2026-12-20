//! [`GrepTool`] — Regex content search across files.
//!
//! Searches file contents using regular expressions, returning matching file paths, line numbers, and line content.

use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::Arc;

#[cfg(test)]
use agent_oxide::sandbox::FilesystemConfig;
use agent_oxide::sandbox::FsError;
use agent_oxide::sandbox::WorkspaceFs;
use agent_oxide::tools::{ProgressStream, ToolError, tool};

/// Arguments for the grep tool.
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrepArgs {
    /// Regular expression to search for.
    #[schemars(
        description = "Regular expression to search for. Rust regex syntax. Examples: 'fn main', 'pub struct \\w+', 'TODO|FIXME', '(?i)error' for case-insensitive."
    )]
    pub pattern: String,

    /// Optional glob to limit which files to search.
    #[schemars(
        description = "Optional glob to limit which files to search. Default: all text files. Example: 'src/**/*.rs' to search only Rust sources. Use when searching broadly returns too much noise."
    )]
    pub path_glob: Option<String>,
}

/// Tool for searching file content with regular expressions.
///
/// # Arguments
///
/// ```json
/// {"pattern": "fn\\s+main", "path_glob": "src/**/*.rs"}
/// ```
///
/// `path_glob` is optional; defaults to searching all files.
#[tool(
    name = "grep",
    description = "Search file contents using a regular expression. Returns every matching \
         line with its file path and line number: `{path}:{line}: {content}`. Use \
         `path_glob` to limit the search to specific files.\n\n\
         When to use: finding where a function, type, or variable is defined or used; \
         searching for error messages or configuration keys; locating all occurrences \
         of a pattern before refactoring.\n\n\
         When NOT to use: finding files by name (use glob), reading a file's contents \
         (use read), searching a single known file (read it and scan — grep searches \
         ALL files and may return noise).\n\n\
         Pattern examples:\n\
         - `fn main` — literal substring match\n\
         - `pub struct \\w+` — regex for struct definitions\n\
         - `TODO|FIXME` — alternation\n\
         - `(?i)error` — case-insensitive (use (?i) prefix)\n\n\
         Returns 'No matches found.' when nothing matches.",
    args = GrepArgs
)]
pub struct GrepTool {
    fs: Arc<WorkspaceFs>,
}

impl GrepTool {
    pub fn new(fs: Arc<WorkspaceFs>) -> Self {
        Self { fs }
    }

    fn execute_stream(
        &self,
        args: GrepArgs,
        _ctx: &agent_oxide::ToolContext,
    ) -> Result<ProgressStream, ToolError> {
        tracing::debug!(
            pattern = %args.pattern,
            path_glob = args.path_glob.as_deref(),
            "Grepping files"
        );
        let matches = self
            .fs
            .grep(&args.pattern, args.path_glob.as_deref())
            .map_err(|e| {
                tracing::warn!(pattern = %args.pattern, error = %e, "Grep failed");
                map_fs_err(e)
            })?;
        tracing::debug!(pattern = %args.pattern, matches = matches.len(), "Grep complete");

        let output = if matches.is_empty() {
            "No matches found.".to_string()
        } else {
            matches
                .iter()
                .map(|m| format!("{}:{}: {}", m.file_path, m.line_number, m.line_content))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ProgressStream::done(output))
    }
}

fn map_fs_err(e: FsError) -> ToolError {
    match e {
        FsError::RegexError(_) => ToolError::InvalidArgs(e.to_string()),
        _ => ToolError::Execution(e.to_string()),
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::tools::Tool;

    fn setup() -> (tempfile::TempDir, GrepTool) {
        let dir = tempfile::tempdir().unwrap();
        let fs = WorkspaceFs::new(dir.path(), &FilesystemConfig::default()).unwrap();
        let tool = GrepTool::new(Arc::new(fs));
        (dir, tool)
    }

    fn write_file(dir: &tempfile::TempDir, path: &str, content: &str) {
        let full = dir.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    }

    #[test]
    fn test_name() {
        let (_dir, tool) = setup();
        assert_eq!(tool.name(), "grep");
    }

    #[test]
    fn test_parameters_schema() {
        let (_dir, tool) = setup();
        let params = tool.parameter_schema();
        assert_eq!(params["type"], "object");
        assert_eq!(params["additionalProperties"], false);
    }

    #[test]
    fn test_grep_find_function() {
        let (dir, tool) = setup();
        write_file(
            &dir,
            "a.rs",
            "fn main() {\n    let x = 1;\n}\nfn test() {}\n",
        );

        let result = Tool::execute_stream(
            &tool,
            r#"{"pattern": "fn "}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        assert!(result.contains("fn main()"));
        assert!(result.contains("fn test()"));
        assert!(!result.contains("let x"));
    }

    #[test]
    fn test_grep_with_path_glob() {
        let (dir, tool) = setup();
        write_file(&dir, "src/lib.rs", "pub fn add() {}");
        write_file(&dir, "tests/test.rs", "fn it_works() {}");

        let result = Tool::execute_stream(
            &tool,
            r#"{"pattern": "fn", "path_glob": "src/**/*.rs"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        let normalized = result.replace('\\', "/");
        assert!(normalized.contains("src/lib.rs"));
        assert!(!normalized.contains("tests/"));
    }

    #[test]
    fn test_grep_no_match() {
        let (dir, tool) = setup();
        write_file(&dir, "f.txt", "hello world\n");

        let result = Tool::execute_stream(
            &tool,
            r#"{"pattern": "NOMATCH"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        assert!(result.contains("No matches"));
    }

    #[test]
    fn test_grep_invalid_regex() {
        let (_dir, tool) = setup();
        let err = Tool::execute_stream(
            &tool,
            r#"{"pattern": "[unclosed"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_missing_pattern() {
        let (_dir, tool) = setup();
        let err =
            Tool::execute_stream(&tool, r#"{}"#, &agent_oxide::ToolContext::default()).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_grep_output_format() {
        let (dir, tool) = setup();
        write_file(&dir, "test.rs", "fn hello() {\n    println!();\n}\n");

        let result = Tool::execute_stream(
            &tool,
            r#"{"pattern": "fn"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        // Format: file_path:line_number: line_content
        assert!(result.contains("test.rs:1: fn hello()"));
    }
}
