//! [`ReadTool`] — File reading with line-numbered output.
//!
//! Reads file contents and returns them in `cat -n` style with
//! line numbers. Supports optional line offset and limit.

use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::Arc;

#[cfg(test)]
use agent_oxide::sandbox::FilesystemConfig;
use agent_oxide::sandbox::FsError;
use agent_oxide::sandbox::WorkspaceFs;
use agent_oxide::tools::{ProgressStream, ToolError, tool};

/// Arguments for the read tool.
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadArgs {
    /// Path to the file, relative to workspace root.
    #[schemars(
        description = "Path to the file, relative to workspace root. Must be a file (not a directory). Always use forward slashes."
    )]
    pub file_path: String,

    /// Line to start reading from (1-indexed).
    #[schemars(description = "Line to start reading from (1-indexed). Omit to start at line 1.")]
    pub offset: Option<u64>,

    /// Maximum lines to return.
    #[schemars(
        description = "Maximum lines to return. Omit for the full file. For large files, set to 100-200 to avoid flooding context."
    )]
    pub limit: Option<u64>,
}

/// Tool for reading file contents.
///
/// # Arguments
///
/// ```json
/// {"file_path": "src/main.rs", "offset": 10, "limit": 50}
/// ```
///
/// `offset` and `limit` are optional integers.
#[tool(
    name = "read",
    description = "Read a file from the workspace and return its contents with line numbers \
         (like `cat -n`). Each output line is prefixed with a 6-digit right-aligned \
         number followed by a tab.\n\n\
         IMPORTANT: Read a file BEFORE editing or writing to it — accurate edits \
         depend on seeing the file's actual current contents. Do NOT re-read a file \
         you just wrote or edited; the write/edit tool would have errored if the \
         change failed, and re-reading wastes context.\n\n\
         When to use: inspecting file contents, reading source code, checking \
         configuration, verifying code before making edits.\n\n\
         When NOT to use: finding files by name (use glob), searching text across \
         files (use grep), listing directory contents (use ls), verifying a completed \
         write/edit (trust the tool result).\n\n\
         For large files, start with limit=100 and increase if needed to avoid \
         flooding the conversation with irrelevant content.",
    args = ReadArgs
)]
pub struct ReadTool {
    fs: Arc<WorkspaceFs>,
}

impl ReadTool {
    pub fn new(fs: Arc<WorkspaceFs>) -> Self {
        Self { fs }
    }

    fn execute_stream(
        &self,
        args: ReadArgs,
        _ctx: &agent_oxide::ToolContext,
    ) -> Result<ProgressStream, ToolError> {
        tracing::debug!(
            path = %args.file_path,
            offset = args.offset,
            limit = args.limit,
            "Reading file"
        );
        let output = self
            .fs
            .read(
                &args.file_path,
                args.offset.map(|n| n as usize),
                args.limit.map(|n| n as usize),
            )
            .map_err(|e| {
                tracing::warn!(path = %args.file_path, error = %e, "Failed to read file");
                map_fs_err(e)
            })?;
        tracing::debug!(path = %args.file_path, bytes = output.len(), "File read complete");
        Ok(ProgressStream::done(output))
    }
}

/// Map an FsError to a ToolError.
fn map_fs_err(e: FsError) -> ToolError {
    match e {
        FsError::NotFound(_) | FsError::NotAFile(_) | FsError::WorkspaceEscape(_) => {
            ToolError::InvalidArgs(e.to_string())
        }
        _ => ToolError::Execution(e.to_string()),
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::tools::Tool;

    fn setup() -> (tempfile::TempDir, ReadTool) {
        let dir = tempfile::tempdir().unwrap();
        let fs = WorkspaceFs::new(dir.path(), &FilesystemConfig::default()).unwrap();
        let tool = ReadTool::new(Arc::new(fs));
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
        assert_eq!(tool.name(), "read");
    }

    #[test]
    fn test_description() {
        let (_dir, tool) = setup();
        assert!(tool.description().contains("workspace"));
    }

    #[test]
    fn test_parameters_schema() {
        let (_dir, tool) = setup();
        let params = tool.parameter_schema();
        assert_eq!(params["type"], "object");
        assert_eq!(params["additionalProperties"], false);
        assert!(
            params["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("file_path"))
        );
    }

    #[test]
    fn test_read_success() {
        let (dir, tool) = setup();
        write_file(&dir, "test.txt", "hello\nworld\n");

        let result = Tool::execute_stream(
            &tool,
            r#"{"file_path": "test.txt"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        assert!(result.contains("hello"));
        assert!(result.contains("world"));
    }

    #[test]
    fn test_read_with_offset_and_limit() {
        let (dir, tool) = setup();
        write_file(&dir, "test.txt", "1\n2\n3\n4\n5\n");

        let mut result = Tool::execute_stream(
            &tool,
            r#"{"file_path": "test.txt", "offset": 2, "limit": 2}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap();
        let output = result.poll_done();
        assert!(!output.contains("     1 "));
        assert!(output.contains("     2 "));
        assert!(output.contains("     3 "));
        assert!(!output.contains("     4 "));
    }

    #[test]
    fn test_read_not_found() {
        let (_dir, tool) = setup();
        let err = Tool::execute_stream(
            &tool,
            r#"{"file_path": "nope.txt"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_read_missing_field() {
        let (_dir, tool) = setup();
        let err =
            Tool::execute_stream(&tool, r#"{}"#, &agent_oxide::ToolContext::default()).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_read_bad_json() {
        let (_dir, tool) = setup();
        let err = Tool::execute_stream(&tool, "garbage", &agent_oxide::ToolContext::default())
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }
}
