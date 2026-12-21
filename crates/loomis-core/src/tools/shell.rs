//! # ShellTool — Command-line execution tool
//!
//! Executes shell commands in the workspace directory with a configurable
//! timeout. Used by the agent to run CLI tools, build scripts, tests, etc.
//!
//! ## Safety
//!
//! Commands are validated through [`ShellFilter`]
//! before execution.  The execution itself delegates to the library's
//! [`ShellRunner`]: env sanitisation
//! (secrets and dangerous variables like `LD_PRELOAD` never reach child
//! processes), a watchdog that kills the **entire process tree** on
//! timeout, and output capture bounded **at read time** — a runaway
//! producer is killed instead of buffering gigabytes before truncation.
//! Output is capped at 100 KB.
//!
//! ## User confirmation
//!
//! The [`SandboxHook`](crate::hooks::SandboxHook) intercepts shell tool
//! calls before they reach `execute_stream()`.  Commands matching an auto-approve
//! prefix run immediately; commands matching a deny-pattern are blocked;
//! everything else prompts the user.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;

use agent_oxide::tools::{ProgressStream, ToolError, tool};

use agent_oxide::sandbox::SandboxConfig;
use agent_oxide::sandbox::ShellRunner;

use agent_oxide::sandbox::shell_filter::ShellFilter;

use crate::shell_util::format_output;

/// Arguments for shell command execution.
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShellArgs {
    /// The shell command to execute.
    #[schemars(
        description = "The shell command to execute. Runs with the workspace root as working directory. On Windows: cmd /C. On Unix: sh -c. Examples: 'cargo build', 'git status', 'npm test'. Do NOT use for cat/ls/find/grep/echo — use the dedicated tools instead."
    )]
    pub command: String,

    /// Max execution time in seconds.
    #[schemars(
        description = "Max execution time in seconds (range: 1-120). Default: 60. The process is killed if exceeded; partial output captured so far is returned. Set shorter for quick commands, longer for builds."
    )]
    pub timeout_secs: Option<u64>,
}

/// Executes arbitrary shell commands within the workspace.
///
/// # Platform shells
///
/// | OS | Shell | Invocation |
/// |----|-------|-----------|
/// | Windows | `cmd.exe` | `cmd /D /S /C <command>` |
/// | Unix | `sh` | `sh -c <command>` |
#[tool(
    name = "shell",
    description = "Execute a shell command in the workspace directory. The command runs inside \
         the workspace root as the working directory.\n\n\
         Output is capped at 100 KB to avoid flooding context. If the command \
         exceeds the timeout it is killed and partial output is returned. Failed \
         commands (non-zero exit code) return an error block starting with \
         `[FAILED — exit code: N]`, followed by any stderr output.\n\n\
         When to use: running build commands (`cargo build`, `npm install`, `make`), \
         running tests (`cargo test`, `pytest`), version control (`git status`, \
         `git diff`, `git log`), any CLI tool without a dedicated equivalent.\n\n\
         IMPORTANT — use dedicated tools instead of shell when possible:\n\
         - Reading files → use read (safer, cat -n format with line numbers)\n\
         - Listing directories → use ls or glob (structured output)\n\
         - Searching content → use grep (structured output with line numbers)\n\
         - Editing files → use edit or write (sandbox-safe, undoable)\n\
         Do NOT use shell to run `cat`, `ls`, `find`, `grep`, `echo`, or `sed` \
         unless you have verified that the dedicated tool cannot accomplish the task.\n\n\
         Timed out or killed commands return partial output — do not assume success \
         when output is incomplete.",
    args = ShellArgs
)]
pub struct ShellTool {
    /// Compiled command classifier (auto-approve / deny / prompt).
    filter: ShellFilter,
    /// Library execution chain — env sanitisation, tree watchdog,
    /// bounded capture, decoding.  Policy-free; the filter above is the
    /// policy gate (the SandboxHook is the user-facing one).
    runner: ShellRunner,
}

impl ShellTool {
    /// Creates a new shell tool from sandbox configuration.
    pub fn new(workspace_root: PathBuf, config: &SandboxConfig) -> Self {
        Self {
            filter: ShellFilter::from_config(config),
            runner: ShellRunner::new(workspace_root, config.shell.clone()),
        }
    }

    fn execute_stream(
        &self,
        args: ShellArgs,
        _ctx: &agent_oxide::ToolContext,
    ) -> Result<ProgressStream, ToolError> {
        let command = args.command;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidArgs(
                "Missing required field: 'command'".into(),
            ));
        }

        // ── Command validation ────────────────────────────────────────
        use agent_oxide::sandbox::shell_filter::CommandVerdict;
        if let CommandVerdict::Blocked { reason } = self.filter.classify(&command) {
            tracing::warn!("Shell command blocked by sandbox policy");
            return Err(ToolError::Execution(format!(
                "Command blocked by sandbox policy: {reason}"
            )));
        }

        // ── Execute via the library ShellRunner ──────────────────────
        // Platform shell selection, env sanitisation, tree watchdog,
        // bounded capture, and decode live in the library; the timeout
        // resolves to the sandbox default when the model omits
        // `timeout_secs`, clamped into `1..=max_timeout_secs`.
        let result = self.runner.run(&command, args.timeout_secs).map_err(|e| {
            tracing::error!(
                error = %e,
                "Failed to spawn shell command"
            );
            ToolError::Execution(e.to_string())
        })?;

        // ── Build result ─────────────────────────────────────────
        let stderr_clean = result.stderr.trim_end();
        let exit_code = result.exit_code;

        match exit_code {
            Some(0) if stderr_clean.is_empty() => {}
            Some(0) => {
                tracing::warn!(
                    exit_code = 0,
                    stderr_len = stderr_clean.len(),
                    "Shell command completed with stderr output"
                );
            }
            Some(code) => {
                tracing::error!(exit_code = code, "Shell command failed");
            }
            None => {
                tracing::error!("Shell command terminated by signal (likely watchdog timeout)");
            }
        }

        Ok(shell_observation(&result))
    }
}

/// Preserve partial output on interruption. Ordinary exit codes remain
/// observations so the model can interpret commands such as grep.
fn shell_observation(result: &agent_oxide::sandbox::shell_runner::ShellOutput) -> ProgressStream {
    let output = format_output(result, "\n\n[stderr]\n");
    if result.timed_out || result.exit_code.is_none() {
        ProgressStream::failed(output)
    } else {
        ProgressStream::done(output)
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::tools::Tool;

    /// Watchdog termination may still yield a numeric exit code on Windows.
    #[tokio::test]
    async fn interrupted_process_fails_with_partial_output() {
        use futures_util::StreamExt;
        for (exit_code, timed_out) in [(Some(1), true), (None, false)] {
            let output = agent_oxide::sandbox::shell_runner::ShellOutput {
                stdout: "partial".into(),
                stderr: String::new(),
                exit_code,
                timed_out,
                truncated: false,
            };
            assert!(matches!(shell_observation(&output).next().await,
                Some(agent_oxide::Progress::Failed(text)) if text.contains("partial")));
        }
    }

    fn make_tool() -> ShellTool {
        ShellTool::new(std::env::current_dir().unwrap(), &SandboxConfig::default())
    }

    // ── Metadata ──────────────────────────────────────────────────

    #[test]
    fn test_name() {
        let tool = make_tool();
        assert_eq!(tool.name(), "shell");
    }

    #[test]
    fn test_description() {
        let tool = make_tool();
        assert!(!tool.description().is_empty());
    }

    #[test]
    fn test_parameters_schema() {
        let tool = make_tool();
        let params = tool.parameter_schema();
        assert_eq!(params["type"], "object");
        assert!(params["properties"]["command"]["type"] == "string");
        assert!(params["required"][0] == "command");
        assert_eq!(
            params["additionalProperties"], false,
            "ShellTool must include additionalProperties: false"
        );
    }

    // ── Execution ─────────────────────────────────────────────────

    #[test]
    fn test_execute_echo() {
        let tool = make_tool();
        let result = Tool::execute_stream(
            &tool,
            r#"{"command": "echo hello"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        assert!(result.contains("hello"), "got: {result}");
    }

    /// Regression: quoted arguments must survive to the shell.
    /// `findstr /c:` with a space in the search string used to be mangled
    /// by CRT-style escaping on Windows (cmd /S /C handling).
    #[cfg(target_os = "windows")]
    #[test]
    fn test_execute_quoted_findstr() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("probe.txt"), "alpha beta\n").unwrap();
        let tool = ShellTool::new(dir.path().to_path_buf(), &SandboxConfig::default());
        let result = Tool::execute_stream(
            &tool,
            r#"{"command": "findstr /n /c:\"alpha beta\" probe.txt"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        assert!(result.contains("alpha beta"), "got: {result}");
    }

    #[test]
    fn test_execute_quoted_echo() {
        let tool = make_tool();
        // Quotes must be preserved, not escaped into backslash-quotes.
        #[cfg(target_os = "windows")]
        let expected = "\"hello world\"";
        #[cfg(not(target_os = "windows"))]
        let expected = "hello world";
        let result = Tool::execute_stream(
            &tool,
            r#"{"command": "echo \"hello world\""}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done();
        let trimmed = result.trim();
        assert_eq!(trimmed, expected, "got: {result}");
        assert!(
            !result.contains("\\\""),
            "backslash-quote escaping must not leak to cmd: {result}"
        );
    }

    #[test]
    fn test_execute_pwd() {
        let tool = make_tool();
        #[cfg(target_os = "windows")]
        let cmd = r#"{"command": "echo %cd%"}"#;
        #[cfg(not(target_os = "windows"))]
        let cmd = r#"{"command": "pwd"}"#;
        let result = Tool::execute_stream(&tool, cmd, &agent_oxide::ToolContext::default())
            .unwrap()
            .poll_done();
        assert!(!result.is_empty());
    }

    #[test]
    fn test_execute_non_zero_exit() {
        let tool = make_tool();
        // exit /b 42 works on Windows; exit 42 works on Unix
        #[cfg(target_os = "windows")]
        let cmd = r#"{"command": "cmd /C exit /b 42"}"#;
        #[cfg(not(target_os = "windows"))]
        let cmd = r#"{"command": "exit 42"}"#;

        let result = Tool::execute_stream(&tool, cmd, &agent_oxide::ToolContext::default())
            .unwrap()
            .poll_done();
        // Should mention the exit code
        assert!(
            result.contains("exit code") || result.contains("42"),
            "got: {result}"
        );
    }

    /// Failed commands must lead with the [FAILED — exit code: N] marker and
    /// include stderr right after it, so the failure reason is scannable.
    #[test]
    fn test_failed_command_shows_exit_code_then_stderr() {
        let tool = make_tool();
        // Write to stderr, then fail
        #[cfg(target_os = "windows")]
        let cmd = r#"{"command": "cmd /C echo boom >&2 & exit /b 3"}"#;
        #[cfg(not(target_os = "windows"))]
        let cmd = r#"{"command": "echo boom >&2; exit 3"}"#;

        let result = Tool::execute_stream(&tool, cmd, &agent_oxide::ToolContext::default())
            .unwrap()
            .poll_done();
        let marker = result
            .find("[FAILED — exit code: 3]")
            .expect("FAILED marker");
        let stderr_pos = result.find("boom").expect("stderr content");
        assert!(
            marker < stderr_pos,
            "exit code marker must precede stderr: {result}"
        );
    }

    #[test]
    fn test_execute_missing_command() {
        let tool = make_tool();
        let result = Tool::execute_stream(
            &tool,
            r#"{"timeout_secs": 5}"#,
            &agent_oxide::ToolContext::default(),
        );
        match result {
            Err(ToolError::InvalidArgs(msg)) => {
                assert!(msg.contains("command"), "got: {msg}");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
    }

    #[test]
    fn test_execute_empty_command() {
        let tool = make_tool();
        let result = Tool::execute_stream(
            &tool,
            r#"{"command": "   "}"#,
            &agent_oxide::ToolContext::default(),
        );
        match result {
            Err(ToolError::InvalidArgs(msg)) => {
                assert!(msg.contains("command"), "got: {msg}");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
    }

    #[test]
    fn test_execute_bad_json() {
        let tool = make_tool();
        let result = Tool::execute_stream(&tool, "not json", &agent_oxide::ToolContext::default());
        match result {
            Err(ToolError::InvalidArgs(msg)) => {
                assert!(msg.contains("invalid args"), "got: {msg}");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
    }

    #[test]
    fn test_execute_no_output() {
        let tool = make_tool();
        // A command that produces no output at all
        #[cfg(target_os = "windows")]
        let cmd = r#"{"command": "cd ."}"#;
        #[cfg(not(target_os = "windows"))]
        let cmd = r#"{"command": "true"}"#;

        let result = Tool::execute_stream(&tool, cmd, &agent_oxide::ToolContext::default())
            .unwrap()
            .poll_done();
        // Should indicate the command ran even though there's no output
        assert!(
            result.contains("no output") || result.is_empty(),
            "got: {result}"
        );
    }

    #[test]
    fn test_execute_with_timeout_in_args() {
        let tool = make_tool();
        let mut result = Tool::execute_stream(
            &tool,
            r#"{"command": "echo fast", "timeout_secs": 10}"#,
            &agent_oxide::ToolContext::default(),
        )
        .expect("should succeed");
        let output = result.poll_done();
        assert!(output.contains("fast"), "got: {output}");
    }

    #[test]
    fn test_execute_stderr_captured() {
        let tool = make_tool();
        // Print to stderr
        #[cfg(target_os = "windows")]
        let cmd = r#"{"command": "cmd /C echo error text >&2"}"#;
        #[cfg(not(target_os = "windows"))]
        let cmd = r#"{"command": "echo error text >&2"}"#;

        let result = Tool::execute_stream(&tool, cmd, &agent_oxide::ToolContext::default())
            .unwrap()
            .poll_done();
        assert!(result.contains("error text"), "got: {result}");
    }
}
