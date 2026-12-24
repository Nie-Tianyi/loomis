//! Hook that enforces plan-mode restrictions and injects plan-mode context.
//!
//! When plan mode is active (toggled via a frontend's `/plan` command), this hook:
//!
//! 1. **Injects** a `[PLAN_MODE]` System message via `before_llm_call` so the
//!    LLM knows it is in read-only research-and-planning mode.
//! 2. **Blocks** write/edit/shell tools via `before_tool_call`, with one
//!    exception: `write` to the designated plan file is allowed.
//!
//! Uses the same patterns as `TodoListHook` (System message injection) and
//! `SandboxHook` (tool blocking).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_oxide::engine::AgentHook;

#[cfg(test)]
use agent_oxide::provider::Message;
use agent_oxide::provider::ToolCall;
use agent_oxide::subagent::SubagentRegistry;

// ── PlanModeState ─────────────────────────────────────────────────────────────

/// Shared plan-mode toggle between a frontend and [`PlanModeHook`].
///
/// The frontend writes `active` when the user toggles `/plan`; the hook reads
/// it on every `before_tool_call` and `before_llm_call`.
pub struct PlanModeState {
    /// Whether plan mode is currently active.
    pub active: AtomicBool,
}

impl Default for PlanModeState {
    fn default() -> Self {
        Self {
            active: AtomicBool::new(false),
        }
    }
}

// ── PlanModeHook ─────────────────────────────────────────────────────────────

/// Marker prefix for the injected plan-mode System message.
/// Follows the same convention as [`TODO_MARKER`](crate::tools::TODO_MARKER).
pub(crate) const PLAN_MODE_MARKER: &str = "[PLAN_MODE]";

/// Tool set a subagent definition may declare and still run in plan mode.
///
/// Subagent tool calls bypass the parent's `before_tool_call`, so a
/// definition declaring `write`/`edit`/`shell` would otherwise let the
/// LLM mutate the workspace from plan mode. A definition is only allowed
/// in plan mode when every declared tool is in this set (empty `tools`
/// — pure-reasoning subagents — is always allowed).
const PLAN_MODE_SUBAGENT_ALLOWED_TOOLS: &[&str] = &["read", "ls", "glob", "grep", "calculator"];

/// Hook that enforces plan-mode tool restrictions and injects plan-mode
/// context into the conversation.
pub struct PlanModeHook {
    /// Shared toggle between frontend and hook.
    plan_mode: Arc<PlanModeState>,
    /// Absolute canonical path to the plan file — the only writable file
    /// while in plan mode. On approval, the plan is archived to
    /// `.loomis/plan/<summary>.md`.
    plan_file_path: PathBuf,
    /// Workspace root, used to resolve relative `file_path` values from
    /// tool-call JSON arguments.
    workspace_root: PathBuf,
    /// Names of all registered subagent tools (definition names).
    all_subagent_names: HashSet<String>,
    /// Subset of [`Self::all_subagent_names`] whose declared tool set is
    /// plan-mode-safe (every tool ∈ [`PLAN_MODE_SUBAGENT_ALLOWED_TOOLS`]).
    allowed_subagents: HashSet<String>,
}

impl PlanModeHook {
    /// Create a new plan-mode hook.
    ///
    /// `plan_file_path` should be an absolute path (e.g.
    /// `workspace_root/.loomis/plan.md`). It is canonicalized here so
    /// path comparisons in `before_tool_call` are reliable.
    ///
    /// `subagent_registry` is snapshotted at construction — subagent
    /// tools are named after their definition's `name` field, and only
    /// definitions whose declared tool set is a subset of the plan-mode
    /// allowlist are callable while plan mode is active.
    pub fn new(
        plan_mode: Arc<PlanModeState>,
        plan_file_path: PathBuf,
        workspace_root: PathBuf,
        subagent_registry: SubagentRegistry,
    ) -> Self {
        // Best-effort canonicalize at construction. If the file doesn't
        // exist yet, canonicalize the parent and join with the filename.
        let plan_file_path = Self::best_effort_canonicalize(&plan_file_path);
        let allowed_tools: HashSet<&str> =
            PLAN_MODE_SUBAGENT_ALLOWED_TOOLS.iter().copied().collect();
        let mut all_subagent_names = HashSet::new();
        let mut allowed_subagents = HashSet::new();
        for def in subagent_registry.list() {
            all_subagent_names.insert(def.name.clone());
            if def.tools.iter().all(|t| allowed_tools.contains(t.as_str())) {
                allowed_subagents.insert(def.name.clone());
            }
        }
        Self {
            plan_mode,
            plan_file_path,
            workspace_root,
            all_subagent_names,
            allowed_subagents,
        }
    }

    /// Canonicalize a path. If it doesn't exist, canonicalize the parent and
    /// join with the filename.
    fn best_effort_canonicalize(path: &Path) -> PathBuf {
        match path.canonicalize() {
            Ok(c) => c,
            Err(_) => {
                let parent = path.parent().and_then(|p| p.canonicalize().ok());
                let filename = path.file_name().unwrap_or_default();
                match parent {
                    Some(p) => p.join(filename),
                    None => path.to_path_buf(),
                }
            }
        }
    }

    /// Check whether a tool's target file matches the plan file.
    ///
    /// Extracts `file_path` from the JSON arguments, resolves it against the
    /// workspace root, canonicalizes, and compares against [`Self::plan_file_path`].
    fn is_plan_file(&self, tool_call: &ToolCall) -> bool {
        let args: &str = &tool_call.function.arguments;
        // Extract "file_path" from the JSON arguments.
        let file_path = match serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| {
                v.get("file_path")
                    .and_then(|f| f.as_str().map(String::from))
            }) {
            Some(p) => p,
            None => return false,
        };

        let candidate = self.workspace_root.join(&file_path);
        let canonical = Self::best_effort_canonicalize(&candidate);
        canonical == self.plan_file_path
    }
}

#[agent_oxide::async_trait]
impl AgentHook for PlanModeHook {
    /// Block write/edit/shell tools when plan mode is active.
    ///
    /// Allowed tools in plan mode:
    /// - `read`, `glob`, `grep`, `ls` — exploration
    /// - `calculator` — quick calculations
    /// - `ask_user_question` — clarifying questions
    /// - `todo` — track planning progress
    /// - subagent tools whose declared tool set is read-only — delegate
    ///   research
    /// - `write` — **only** when writing to the plan file
    ///
    /// Blocked tools in plan mode:
    /// - `edit` — blocked entirely
    /// - `shell` — blocked entirely
    /// - `write` — blocked unless targeting the plan file
    /// - subagent tools declaring `write`/`edit`/`shell` — their internal
    ///   calls bypass this hook, so they must be vetted by declaration
    async fn before_tool_call(
        &self,
        _session_id: &str,
        tool_call: &ToolCall,
        _ctx: &agent_oxide::ToolContext,
    ) -> Result<(), agent_oxide::engine::AgentError> {
        if !self.plan_mode.active.load(Ordering::SeqCst) {
            return Ok(());
        }

        let name = tool_call.function.name.as_str();

        // Subagent tools — allow only definitions whose declared tool set
        // is plan-mode-safe (subagent internal calls never reach this hook).
        if self.all_subagent_names.contains(name) {
            if self.allowed_subagents.contains(name) {
                return Ok(());
            }
            tracing::warn!(tool = %name, "Blocked subagent with non-read-only tools while in plan mode");
            return Err(agent_oxide::engine::AgentError::ToolRejected {
                name: name.into(),
                reason: "This subagent has tools not allowed in plan mode (write/edit/shell)."
                    .into(),
            });
        }

        match name {
            // Read-only exploration tools — always allowed.
            "read" | "ls" | "glob" | "grep" | "calculator" => Ok(()),

            // Interactive tools — allowed; the LLM may need to ask questions
            // or track progress during planning.
            "ask_user_question" | "todo" => Ok(()),

            // Self-management tools — always allowed so the LLM can enter/exit
            // plan mode autonomously.
            "enter_plan_mode" | "exit_plan_mode" => Ok(()),

            // Write — allowed ONLY when targeting the plan file.
            "write" => {
                if self.is_plan_file(tool_call) {
                    Ok(())
                } else {
                    tracing::warn!(
                        tool = %name,
                        path = %self.plan_file_path.display(),
                        "Blocked write to non-plan file while in plan mode",
                    );
                    Err(agent_oxide::engine::AgentError::ToolRejected {
                        name: name.into(),
                        reason: format!(
                            "Write is only allowed to the plan file in plan mode: {}",
                            self.plan_file_path.display()
                        ),
                    })
                }
            }

            // Edit — blocked entirely. The LLM should use `write` to the plan file instead.
            "edit" => {
                tracing::warn!(tool = %name, "Blocked edit tool while in plan mode");
                Err(agent_oxide::engine::AgentError::ToolRejected {
                    name: name.into(),
                    reason:
                        "Edit is blocked in plan mode. Use write to update the plan file instead."
                            .into(),
                })
            }

            // Shell — blocked entirely. No shell commands in plan mode.
            "shell" => {
                tracing::warn!(tool = %name, "Blocked shell tool while in plan mode");
                Err(agent_oxide::engine::AgentError::ToolRejected {
                    name: name.into(),
                    reason: "Shell is blocked in plan mode (read-only).".into(),
                })
            }

            // Unknown / unexpected tools — conservative: block.
            _ => {
                tracing::warn!(tool = %name, "Blocked unknown tool while in plan mode");
                Err(agent_oxide::engine::AgentError::ToolRejected {
                    name: name.into(),
                    reason: format!("Tool '{name}' is not allowed in plan mode."),
                })
            }
        }
    }

    /// Keep one plan instruction while active and retire it when inactive.
    /// Unchanged instructions produce no event.
    async fn before_llm_call(
        &self,
        _session_id: &str,
        mem: &agent_oxide::Memory,
        _ctx: &mut agent_oxide::HookContext<'_>,
    ) -> Result<Option<agent_oxide::memory::ContextPatch>, agent_oxide::AgentError> {
        let mut contents = Vec::new();
        if self.plan_mode.active.load(Ordering::SeqCst) {
            // Build the plan-mode system message from the prompt template.
            let plan_file_str = self.plan_file_path.display().to_string();
            let content = format!(
                "{PLAN_MODE_MARKER}\n\n{}",
                include_str!("../../prompts/plan_mode.md")
                    .replace("{plan_file_path}", &plan_file_str)
            );
            contents.push(content);
        }
        Ok(mem.system_patch("plan_mode", PLAN_MODE_MARKER, contents)?)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::memory::Memory;
    use agent_oxide::provider::{Role, ToolCallFunction, ToolCallKind};

    fn make_state(active: bool) -> Arc<PlanModeState> {
        Arc::new(PlanModeState {
            active: AtomicBool::new(active),
        })
    }

    fn make_hook(active: bool, plan_file: &Path, workspace: &Path) -> PlanModeHook {
        make_hook_with_subagents(active, plan_file, workspace, &[])
    }

    /// Discover a registry from temp `*.md` definition files — each entry
    /// is `(name, declared tools)`. The registry owns its data, so the
    /// temp dir may be dropped after discovery.
    fn registry_with(defs: &[(&str, &[&str])]) -> SubagentRegistry {
        let tmp = tempfile::tempdir().unwrap();
        for (name, tools) in defs {
            let tools_line = if tools.is_empty() {
                String::new()
            } else {
                format!("tools: [{}]\n", tools.join(", "))
            };
            std::fs::write(
                tmp.path().join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: Subagent {name}.\n{tools_line}---\nBody."),
            )
            .unwrap();
        }
        SubagentRegistry::discover(&[tmp.path().to_path_buf()])
    }

    fn make_hook_with_subagents(
        active: bool,
        plan_file: &Path,
        workspace: &Path,
        defs: &[(&str, &[&str])],
    ) -> PlanModeHook {
        PlanModeHook::new(
            make_state(active),
            plan_file.to_path_buf(),
            workspace.to_path_buf(),
            registry_with(defs),
        )
    }

    fn make_tool_call(name: &str, args: &str) -> ToolCall {
        ToolCall {
            index: 0,
            id: "test-id".into(),
            kind: ToolCallKind::Function,
            function: ToolCallFunction {
                name: name.into(),
                arguments: args.into(),
            },
        }
    }

    fn make_write_args(file_path: &str) -> String {
        format!(r#"{{"file_path":"{file_path}","content":"test"}}"#)
    }

    // ── Tool blocking tests ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_read_tool_allowed_in_plan_mode() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        let tc = make_tool_call("read", r#"{"file_path":"src/main.rs"}"#);
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_write_tool_blocked_for_non_plan_file() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        let tc = make_tool_call("write", &make_write_args("src/main.rs"));
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_write_tool_allowed_for_plan_file() {
        // Use a temp directory so canonicalization works.
        let tmp = std::env::temp_dir().join("loomis-plan-test");
        let _ = std::fs::create_dir_all(&tmp);
        let plan_file = tmp.join(".loomis").join("plan.md");
        // Create the plan file so canonicalize works.
        if let Some(parent) = plan_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&plan_file, "");

        let hook = make_hook(true, &plan_file, &tmp);

        // Use the absolute path of the plan file as file_path.
        let abs_path = plan_file.display().to_string();
        let args = format!(
            r#"{{"file_path":"{}","content":"plan"}}"#,
            abs_path.replace('\\', "/")
        );
        let tc = make_tool_call("write", &args);
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_ok()
        );

        // Clean up.
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_edit_blocked_in_plan_mode() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        let tc = make_tool_call(
            "edit",
            r#"{"file_path":"src/main.rs","old_string":"x","new_string":"y"}"#,
        );
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_shell_blocked_in_plan_mode() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        let tc = make_tool_call("shell", r#"{"command":"ls"}"#);
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_all_tools_allowed_when_not_in_plan_mode() {
        let hook = make_hook_with_subagents(
            false,
            Path::new("/ws/.loomis/plan.md"),
            Path::new("/ws"),
            &[("investigator", &["read", "grep"])],
        );
        for (name, args) in [
            ("read", r#"{"file_path":"x"}"#),
            ("write", &make_write_args("src/main.rs")),
            (
                "edit",
                r#"{"file_path":"x","old_string":"a","new_string":"b"}"#,
            ),
            ("shell", r#"{"command":"ls"}"#),
            ("glob", r#"{"pattern":"*"}"#),
            ("grep", r#"{"pattern":"foo"}"#),
            ("ls", r#"{"path":"."}"#),
            ("calculator", r#"{"expression":"1+1"}"#),
            ("ask_user_question", r#"{"questions":[]}"#),
            ("todo", r#"{"todos":[]}"#),
            ("investigator", r#"{"description":"x","prompt":"y"}"#),
            ("enter_plan_mode", "{}"),
            ("exit_plan_mode", "{}"),
        ] {
            let tc = make_tool_call(name, args);
            assert!(
                hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                    .await
                    .is_ok(),
                "tool '{name}' should be allowed when not in plan mode"
            );
        }
    }

    #[tokio::test]
    async fn test_subagent_allowed_in_plan_mode() {
        // Read-only tool set ⊆ plan-mode allowlist → allowed.
        let hook = make_hook_with_subagents(
            true,
            Path::new("/ws/.loomis/plan.md"),
            Path::new("/ws"),
            &[("investigator", &["read", "grep"])],
        );
        let tc = make_tool_call(
            "investigator",
            r#"{"description":"research","prompt":"explore"}"#,
        );
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_subagent_with_shell_blocked_in_plan_mode() {
        // Declares `shell` — its internal calls bypass this hook, so the
        // whole subagent must be blocked in plan mode.
        let hook = make_hook_with_subagents(
            true,
            Path::new("/ws/.loomis/plan.md"),
            Path::new("/ws"),
            &[("sheller", &["read", "shell"])],
        );
        let tc = make_tool_call("sheller", r#"{"description":"x","prompt":"run"}"#);
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_subagent_empty_tools_allowed_in_plan_mode() {
        // Pure-reasoning subagent (no tools) is safe in plan mode.
        let hook = make_hook_with_subagents(
            true,
            Path::new("/ws/.loomis/plan.md"),
            Path::new("/ws"),
            &[("thinker", &[])],
        );
        let tc = make_tool_call("thinker", r#"{"description":"x","prompt":"think"}"#);
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_unknown_subagent_blocked_in_plan_mode() {
        // A subagent not present in the snapshot falls through to the
        // unknown-tool arm — conservative block.
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        let tc = make_tool_call("investigator", r#"{"description":"x","prompt":"y"}"#);
        assert!(
            hook.before_tool_call("test", &tc, &agent_oxide::ToolContext::default())
                .await
                .is_err()
        );
    }

    // ── System message injection tests ─────────────────────────────────────

    #[tokio::test]
    async fn test_injects_plan_mode_system_message_when_active() {
        let plan_file = Path::new("/ws/.loomis/plan.md");
        let hook = make_hook(true, plan_file, Path::new("/ws"));
        let mut memory = Memory::new();

        // Pre-seed with a normal System message.
        {
            let mem = &mut memory;
            mem.push(Message::new(Role::System, "Normal system prompt"));
        }

        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let plan_msg = mem.messages().iter().find(|m| {
            m.role == Role::System
                && m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(PLAN_MODE_MARKER)
        });
        assert!(plan_msg.is_some(), "expected [PLAN_MODE] System message");
        let content = &plan_msg.unwrap().content.text_preview();
        assert!(
            content.contains("PLAN MODE"),
            "should contain PLAN MODE heading"
        );
        assert!(
            content.contains(plan_file.display().to_string().as_str()),
            "should contain plan file path"
        );
    }

    #[tokio::test]
    async fn test_removes_plan_mode_system_message_when_inactive() {
        let hook = make_hook(false, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        let mut memory = Memory::new();

        // Pre-seed with a [PLAN_MODE] message.
        {
            let mem = &mut memory;
            mem.push(Message::new(
                Role::System,
                format!("{PLAN_MODE_MARKER}\n\nPlan mode instructions."),
            ));
            mem.push(Message::new(Role::System, "Normal system prompt"));
        }

        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let plan_count = mem
            .messages()
            .iter()
            .filter(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(PLAN_MODE_MARKER)
            })
            .count();
        assert_eq!(plan_count, 0, "[PLAN_MODE] message should be removed");
        assert!(
            mem.messages()
                .iter()
                .any(|m| m.role == Role::System && m.content == "Normal system prompt"),
            "non-plan System message should be preserved"
        );
    }

    #[tokio::test]
    async fn test_replaces_existing_plan_mode_message() {
        let plan_file = Path::new("/ws/.loomis/plan.md");
        let hook = make_hook(true, plan_file, Path::new("/ws"));
        let mut memory = Memory::new();

        // Pre-seed with an old [PLAN_MODE] message.
        {
            let mem = &mut memory;
            mem.push(Message::new(
                Role::System,
                format!("{PLAN_MODE_MARKER}\n\nOld plan mode content."),
            ));
        }

        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let plan_count = mem
            .messages()
            .iter()
            .filter(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(PLAN_MODE_MARKER)
            })
            .count();
        assert_eq!(
            plan_count, 1,
            "should still have exactly one [PLAN_MODE] message"
        );
        let plan_msg = mem
            .messages()
            .iter()
            .find(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(PLAN_MODE_MARKER)
            })
            .unwrap();
        assert!(
            !plan_msg.content.text_preview().contains("Old plan mode"),
            "should NOT contain old content, got: {}",
            plan_msg.content.text_preview()
        );
    }

    #[tokio::test]
    async fn test_todo_and_ask_user_question_allowed_in_plan_mode() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        assert!(
            hook.before_tool_call(
                "test",
                &make_tool_call("todo", r#"{"todos":[]}"#),
                &agent_oxide::ToolContext::default()
            )
            .await
            .is_ok()
        );
        assert!(
            hook.before_tool_call(
                "test",
                &make_tool_call("ask_user_question", r#"{"questions":[]}"#),
                &agent_oxide::ToolContext::default()
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn test_enter_and_exit_plan_mode_allowed_when_active() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        assert!(
            hook.before_tool_call(
                "test",
                &make_tool_call("enter_plan_mode", "{}"),
                &agent_oxide::ToolContext::default()
            )
            .await
            .is_ok()
        );
        assert!(
            hook.before_tool_call(
                "test",
                &make_tool_call("exit_plan_mode", "{}"),
                &agent_oxide::ToolContext::default()
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn test_unknown_tool_blocked_in_plan_mode() {
        let hook = make_hook(true, Path::new("/ws/.loomis/plan.md"), Path::new("/ws"));
        assert!(
            hook.before_tool_call(
                "test",
                &make_tool_call("unknown_tool", r#"{}"#),
                &agent_oxide::ToolContext::default()
            )
            .await
            .is_err()
        );
    }
}
