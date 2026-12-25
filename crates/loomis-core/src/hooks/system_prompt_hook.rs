//! Hook that seeds the initial system messages into memory at creation and after a clear.
//!
//! Pushes three `Role::System` messages:
//! 1. Main system prompt (from `prompts/system.md` with dynamic tool list)
//! 2. Environment context (platform, OS, shell, cwd, date, git)
//! 3. Project rules (LOOMIS.md → AGENTS.md → CLAUDE.md)
//!
//! Seeding is idempotent via a content marker — after `/new`
//! (ClearConversation) or a process restart that loads a saved conversation,
//! the hook detects the existing messages and skips.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_oxide::engine::AgentHook;

use agent_oxide::provider::{Message, Role};
use agent_oxide::skills::SkillRegistry;
use agent_oxide::subagent::SubagentRegistry;

/// Marker prefix that identifies core system prompt messages.
///
/// Used for content-based dedup (replaces the previous `AtomicBool` guard —
/// see [`SystemPromptHook::before_llm_call`]) and for selective preservation
/// across `/new` in frontends.  Follows the same convention as `[SKILL]`,
/// `[PROFILE]`, `[TODO]`, and `[PLAN_MODE]`.
pub(crate) const SYSPROMPT_MARKER: &str = "[SYSPROMPT]";

/// Project-level rules file candidates, in priority order.
const PROJECT_RULES_FILES: &[&str] = &["LOOMIS.md", "AGENTS.md", "CLAUDE.md"];

// ── SystemPromptHook ─────────────────────────────────────────────────────────────

/// Seeds the three initial system messages on `before_llm_call`.
///
/// Deduplication is content-based: if any `[SYSPROMPT]` message is already
/// present in memory (survived `/new`, or was loaded from a saved
/// conversation after a process restart), seeding is skipped.  This is
/// robust where the previous `AtomicBool` guard was not — a fresh process
/// has `seeded == false`, so restart + load would have re-seeded duplicates.
pub struct SystemPromptHook {
    workspace_root: PathBuf,
    tool_names: Vec<String>,
    skill_registry: Arc<SkillRegistry>,
    subagent_registry: Arc<SubagentRegistry>,
}

impl SystemPromptHook {
    pub fn new(
        workspace_root: PathBuf,
        tool_names: Vec<String>,
        skill_registry: Arc<SkillRegistry>,
        subagent_registry: Arc<SubagentRegistry>,
    ) -> Self {
        Self {
            workspace_root,
            tool_names,
            skill_registry,
            subagent_registry,
        }
    }
}

impl SystemPromptHook {
    /// Collect the workspace seed once before the session is created.
    pub fn initial_messages(&self) -> Vec<Message> {
        let mut mem = Vec::new();
        // 1. Main system prompt (dynamic tool list + skill list + subagent list)
        mem.push(Message::new(
            Role::System,
            format!(
                "{SYSPROMPT_MARKER}\n\n{}",
                build_system_prompt(
                    &self.tool_names,
                    &self.skill_registry,
                    &self.subagent_registry,
                )
            ),
        ));

        // 2. Environment context (platform, shell, cwd, date, git)
        mem.push(Message::new(
            Role::System,
            format!(
                "{SYSPROMPT_MARKER}\n\n{}",
                build_environment_context(&self.workspace_root)
            ),
        ));

        // 3. Project rules (LOOMIS.md → AGENTS.md → CLAUDE.md)
        if let Some(rules) = try_load_project_rules(&self.workspace_root) {
            mem.push(Message::new(
                Role::System,
                format!("{SYSPROMPT_MARKER}\n\n{rules}"),
            ));
        }

        mem
    }
}

#[agent_oxide::async_trait]
impl AgentHook for SystemPromptHook {
    async fn before_llm_call(
        &self,
        _session_id: &str,
        mem: &agent_oxide::Memory,
        _ctx: &mut agent_oxide::HookContext<'_>,
    ) -> Result<Option<agent_oxide::memory::ContextPatch>, agent_oxide::AgentError> {
        if mem.messages().iter().any(|m| {
            m.role == Role::System
                && m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(SYSPROMPT_MARKER)
        }) {
            return Ok(None);
        }
        let contents = self
            .initial_messages()
            .into_iter()
            .map(|msg| msg.content.text_preview().into_owned())
            .collect();
        Ok(mem.system_patch("system_prompt", SYSPROMPT_MARKER, contents)?)
    }
}

// ── System Prompt ─────────────────────────────────────────────────────────────────

/// Build the main system prompt with tool list, skill list, and subagent
/// list injected dynamically.
///
/// Loaded from `prompts/system.md` at compile time via `include_str!()`.
/// `{tool_list}`, `{skill_list}`, and `{subagent_list}` are dynamic —
/// simple `str::replace` handles them.
fn build_system_prompt(
    tool_names: &[String],
    skill_registry: &SkillRegistry,
    subagent_registry: &SubagentRegistry,
) -> String {
    let tool_list = tool_names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");

    // The framework renders the section (with its own "## Available skills"
    // heading); fall back to an explicit empty section when no skills exist.
    let skill_list = skill_registry.system_prompt_section().unwrap_or_else(|| {
        "## Available skills\n\n(none available. Define skills as .md files in .loomis/skills/)"
            .to_string()
    });

    let subagent_list = subagent_registry
        .names()
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");

    include_str!("../../prompts/system.md")
        .replace("{tool_list}", &tool_list)
        .replace("{skill_list}", &skill_list)
        .replace("{subagent_list}", &subagent_list)
}

// ── Environment Context ─────────────────────────────────────────────────────────

/// Build a System message with runtime environment information.
fn build_environment_context(workspace_root: &Path) -> String {
    let platform = format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH);
    let os_ver = detect_os_version();
    let shell = detect_shell();
    let cwd = workspace_root.display().to_string();
    let date = agent_oxide::util::iso8601_now();
    let git_info = detect_git_info(workspace_root);

    let mut block = format!(
        "\
## Environment

- Platform: {platform}
- OS version: {os_ver}
- Shell: {shell}
- Workspace: {cwd}
- Date: {date}"
    );

    if let Some(git) = git_info {
        block.push_str(&format!("\n- Git: {git}"));
    }

    block
}

/// Best-effort OS version string.
fn detect_os_version() -> String {
    if cfg!(windows) {
        for (cmd, args) in [
            (
                "powershell",
                &[
                    "-NoProfile",
                    "-Command",
                    "[System.Environment]::OSVersion.VersionString",
                ] as &[_],
            ),
            ("cmd", &["/C", "ver"] as &[_]),
        ] {
            if let Ok(out) = std::process::Command::new(cmd).args(args).output()
                && out.status.success()
            {
                let s = String::from_utf8_lossy(&out.stdout);
                let s = s.trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
        std::env::consts::OS.to_string()
    } else {
        match std::process::Command::new("uname").args(["-srm"]).output() {
            Ok(out) => {
                let s = String::from_utf8_lossy(&out.stdout);
                s.trim().to_string()
            }
            Err(_) => format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        }
    }
}

/// Report the shell backend used for command execution (not the parent
/// terminal — on Windows commands always run via `cmd`, see ShellTool).
fn detect_shell() -> String {
    if std::env::var("MSYSTEM").is_ok() || std::env::var("MINGW_PREFIX").is_ok() {
        return "Git Bash (MSYS2 / MinGW)".to_string();
    }
    #[cfg(windows)]
    {
        // Commands always execute via `cmd /C` regardless of the terminal
        // Loomis was launched from — report the real backend, not the
        // parent shell (which used to claim "PowerShell" via PSModulePath).
        "cmd".to_string()
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "unknown".to_string())
    }
}

/// Best-effort git branch and dirty-status string.
///
/// Returns `None` when git is not installed or we're not inside a repo.
fn detect_git_info(workspace_root: &Path) -> Option<String> {
    let branch = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(workspace_root)
        .output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                let s = s.trim().to_string();
                if !s.is_empty() { Some(s) } else { None }
            } else {
                None
            }
        })?;

    let dirty = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(workspace_root)
        .output()
        .ok()
        .map(|out| !String::from_utf8_lossy(&out.stdout).trim().is_empty())
        .unwrap_or(false);

    let status = if dirty { "dirty" } else { "clean" };
    Some(format!("branch `{branch}`, {status}"))
}

// ── Project Rules ───────────────────────────────────────────────────────────────

/// Try to load project-level rules from the workspace root.
///
/// Resolution priority: `LOOMIS.md` → `AGENTS.md` → `CLAUDE.md`.
/// Include the first readable, nonblank UTF-8 file in full. Skip missing
/// or blank candidates, warn on other read errors and return `None` if
/// no candidate is usable.
fn try_load_project_rules(workspace_root: &Path) -> Option<String> {
    for filename in PROJECT_RULES_FILES {
        let path = workspace_root.join(filename);
        match std::fs::read_to_string(&path) {
            Ok(content) if !content.trim().is_empty() => {
                tracing::debug!(
                    file = %filename,
                    path = %path.display(),
                    bytes = content.len(),
                    "Loaded project rules",
                );
                return Some(format!("## Project Rules ({filename})\n\n{content}"));
            }
            Ok(_) => {
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                continue;
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "Cannot read project rules file");
                continue;
            }
        }
    }
    None
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_oxide::memory::Memory;

    use super::*;

    fn make_hook() -> SystemPromptHook {
        SystemPromptHook::new(
            PathBuf::from("."),
            vec!["read".to_string(), "write".to_string()],
            Arc::new(SkillRegistry::empty()),
            Arc::new(SubagentRegistry::empty()),
        )
    }

    /// Check both session creation and reseeding after a clear. The final
    /// instruction sits beyond the old cutoff in a multilingual rules file.
    #[tokio::test]
    async fn long_project_rules_survive_initial_and_repeated_seeding() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let rules = format!("{}最后一条规则。\n", "Project rule 项目规则\n".repeat(1200));
        std::fs::write(workspace.path().join("LOOMIS.md"), &rules)?;
        let hook = SystemPromptHook {
            workspace_root: workspace.path().to_owned(),
            ..make_hook()
        };
        let expected = format!("{SYSPROMPT_MARKER}\n\n## Project Rules (LOOMIS.md)\n\n{rules}");

        // Empty memory exercises the hook's patch path independently of creation.
        let initial = hook.initial_messages();
        let mut memory = Memory::new();
        crate::hooks::edit(&hook, &mut memory).await;
        for messages in [initial.as_slice(), memory.messages()] {
            assert!(messages.iter().any(|message| {
                message.role == Role::System && message.content.as_text() == Some(expected.as_str())
            }));
        }
        Ok(())
    }

    /// All seeded messages must carry the `[SYSPROMPT]` marker so they can
    /// be detected for dedup and selective preservation.
    #[tokio::test]
    async fn seeds_marked_system_prompts_on_empty_memory() {
        let hook = make_hook();
        let mut memory = Memory::new();

        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        assert!(
            !mem.messages().is_empty(),
            "expected system prompts to be seeded"
        );
        for m in mem.messages().iter() {
            assert_eq!(m.role, Role::System);
            assert!(
                m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(SYSPROMPT_MARKER),
                "every seeded message must start with {SYSPROMPT_MARKER}, got: {}",
                m.content
                    .text_preview()
                    .chars()
                    .take(40)
                    .collect::<String>()
            );
        }
    }

    /// The core regression: after a process restart, the saved conversation
    /// is loaded with `[SYSPROMPT]` messages already present.  The hook must
    /// NOT seed again (the previous `AtomicBool` guard would have reset and
    /// pushed a duplicate set on every restart).
    #[tokio::test]
    async fn skips_when_marker_already_present() {
        let hook = make_hook();
        let mut memory = Memory::new();

        // Simulate a loaded conversation: one [SYSPROMPT] message + history.
        {
            let mem = &mut memory;
            mem.push(Message::new(
                Role::System,
                format!("{SYSPROMPT_MARKER}\n\nLoaded main prompt"),
            ));
            mem.push(Message::new(Role::System, "unrelated system message"));
            mem.push(Message::new(Role::User, "previous user message"));
        }
        let before: Vec<String> = memory
            .messages()
            .iter()
            .map(|m| m.content.text_preview().into_owned())
            .collect();

        crate::hooks::edit(&hook, &mut memory).await;

        let after: Vec<String> = memory
            .messages()
            .iter()
            .map(|m| m.content.text_preview().into_owned())
            .collect();
        assert_eq!(
            before, after,
            "before_llm_call must be a no-op when [SYSPROMPT] is already present"
        );
    }

    /// Repeated calls in the same process are no-ops too.
    #[tokio::test]
    async fn repeated_calls_do_not_accumulate() {
        let hook = make_hook();
        let mut memory = Memory::new();

        crate::hooks::edit(&hook, &mut memory).await;
        let first_count = memory
            .messages()
            .iter()
            .filter(|m| {
                m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(SYSPROMPT_MARKER)
            })
            .count();
        // Main + environment are always seeded; project rules depend on the
        // test working directory, so only assert the minimum.
        assert!(
            first_count >= 2,
            "expected at least two core system prompts"
        );

        crate::hooks::edit(&hook, &mut memory).await;
        crate::hooks::edit(&hook, &mut memory).await;

        let sysprompt_count = memory
            .messages()
            .iter()
            .filter(|m| {
                m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(SYSPROMPT_MARKER)
            })
            .count();
        assert_eq!(
            sysprompt_count, first_count,
            "repeated before_llm_call must not add more system prompts"
        );
    }
}
