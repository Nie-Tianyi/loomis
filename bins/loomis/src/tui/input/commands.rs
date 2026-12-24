//! Dispatch literal slash commands. Unknown names remain ordinary prompts.
use super::{App, ChatMessage, RuntimeCommand};
use crate::tui::keyboard::{cancel_shortcut_label, copy_shortcut_label, paste_shortcut_label};
use loomis_core::ApproveOutcome;

impl App {
    /// Execute local actions immediately and return driver work to the event loop.
    pub(super) fn dispatch_slash(&mut self, raw: &str, expanded: String) -> Option<RuntimeCommand> {
        let (name, rest) = raw
            .split_once(char::is_whitespace)
            .map_or((raw, ""), |(name, arguments)| (name, arguments.trim()));
        match name {
            "/rename" => Some(RuntimeCommand::SaveSession(Some(rest.to_owned()))),
            "/save" => Some(RuntimeCommand::SaveSession(
                (!rest.is_empty()).then(|| rest.to_owned()),
            )),
            "/resume" if !rest.is_empty() => Some(RuntimeCommand::OpenSession(rest.into())),
            "/resume" | "/threads" => {
                self.runtime.send(RuntimeCommand::ListSessions);
                None
            }
            "/skill" if !rest.is_empty() => Some(RuntimeCommand::LoadSkill(rest.into())),
            "/skill" => {
                let available = self.skill_registry.names().join(", ");
                let content = if available.is_empty() {
                    "No skills available. Define skill .md files in .loomis/skills/.".into()
                } else {
                    format!("Usage: /skill <name>\nAvailable: {available}")
                };
                self.show_notice(content);
                None
            }
            "/exit" => {
                self.should_quit = true;
                Some(RuntimeCommand::Shutdown)
            }
            "/clear" => Some(RuntimeCommand::ClearContext),
            "/new" => Some(RuntimeCommand::ClearConversation),
            "/plan" => self.plan_command(rest),
            "/approve" => {
                self.approve_command();
                None
            }
            "/stats" => {
                let (len, chars) = self.runtime.memory_stats();
                let content = format!("Messages: {len}  |  Characters: {chars}");
                self.show_notice(content);
                None
            }
            "/tools" => {
                let content = if self.tool_names.is_empty() {
                    "No tools registered.".to_string()
                } else {
                    self.tool_names
                        .iter()
                        .enumerate()
                        .map(|(i, name)| format!("  {}. {}", i + 1, name))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                self.show_notice(content);
                None
            }
            "/init" => {
                // Trailing text is appended as an additional instruction —
                // "/init 记得带上日志" tells the agent what to focus on.
                // The base prompt is owned by loomis-core (it embeds init.md).
                let prompt =
                    self.runtime
                        .init_prompt(if rest.is_empty() { None } else { Some(rest) });
                self.messages.push(ChatMessage::System {
                    content: "Initializing project documentation…\n\
                              I'll explore the codebase, ask a few questions, \
                              and create or update LOOMIS.md."
                        .into(),
                    timestamp: ChatMessage::now_timestamp(),
                });
                Some(RuntimeCommand::RunAgent(prompt.into()))
            }
            "/help" => {
                self.show_notice(help_text());
                None
            }
            _ => Some(self.start_prompt(expanded)),
        }
    }

    /// Append local feedback without adding it to model context.
    pub(super) fn show_notice(&mut self, content: String) {
        self.messages.push(ChatMessage::System {
            content,
            timestamp: ChatMessage::now_timestamp(),
        });
    }

    /// Toggle a bare plan request or start a prompt with planning enabled.
    fn plan_command(&mut self, rest: &str) -> Option<RuntimeCommand> {
        let was_active = self.runtime.plan_mode_active();
        let new_state = !rest.is_empty() || !was_active;
        self.runtime.set_plan_mode(new_state);

        let plan_path = self.workspace_root.join(".loomis").join("plan.md");
        let content = if new_state && !was_active {
            if let Some(parent) = plan_path.parent()
                && let Err(error) = std::fs::create_dir_all(parent)
            {
                self.show_notice(format!(
                    "Could not prepare plan directory {}: {error}",
                    parent.display()
                ));
            }
            format!(
                "Plan mode activated. Plan file: {}\nUse /plan again to deactivate, or /approve to exit plan mode.",
                plan_path.display()
            )
        } else if !new_state {
            "Plan mode deactivated. Full access restored.".into()
        } else {
            // "/plan <text>" while already in plan mode — the request
            // is forwarded below; no state-change announcement.
            String::new()
        };

        if !content.is_empty() {
            self.show_notice(content);
        }
        (!rest.is_empty()).then(|| self.start_prompt(rest.to_owned()))
    }

    /// Report the runtime's approval result, including any archive warning.
    fn approve_command(&mut self) {
        match self.runtime.approve_plan() {
            ApproveOutcome::NotInPlanMode => {
                self.messages.push(ChatMessage::System {
                    content: "Not in plan mode. Use /plan first to enter plan mode.".into(),
                    timestamp: ChatMessage::now_timestamp(),
                });
            }
            ApproveOutcome::Approved { archive } => {
                let archive_msg = match archive {
                    Ok(Some(path)) => format!("Plan archived to: {}", path.display()),
                    Ok(None) => String::new(),
                    Err(e) => e, // already "Warning: failed to archive plan: …"
                };
                let content = if archive_msg.is_empty() {
                    "Plan approved! Plan mode deactivated. You can now execute the plan.".into()
                } else {
                    format!(
                        "Plan approved! Plan mode deactivated. {archive_msg}. \
                                 You can now execute the plan."
                    )
                };
                self.show_notice(content);
            }
        }
    }
}

/// Build help using the shortcuts of the current platform.
fn help_text() -> String {
    let copy_shortcut = format!("  {:<13} — copy selected text", copy_shortcut_label());
    let paste_shortcut = format!("  {:<13} — paste from clipboard", paste_shortcut_label());
    let cancel_shortcut = format!(
        "  {:<13} — cancel generation / exit",
        cancel_shortcut_label()
    );

    [
        "Commands:",
        "  /exit          — quit",
        "  /new           — start a new conversation",
        "  /clear         — clear context, retaining session history",
        "  /rename <title> — change the display title",
        "  /image <path|URL|clipboard>   Attach an image, then Enter to send",
        "  /init [text]   — initialize or update project rules (LOOMIS.md);",
        "                    text = extra instruction for the init agent",
        "  /plan [text]   — toggle plan mode (read-only research & planning);",
        "                    with text, enter plan mode and make the plan",
        "  /approve       — approve plan and exit plan mode",
        "  /save [title]   — confirm writes and optionally rename",
        "  /resume [UUID] — restore by UUID or open the picker",
        "  /threads       — open thread picker",
        "  /stats         — memory statistics",
        "  /tools         — list registered tools",
        "  /skill <name>  — load a named skill",
        "  /help          — show this message",
        "",
        "Shell prefix:",
        "  !<cmd>  — run a shell command and share output with the agent",
        "  !!text  — literal text starting with '!' (not a shell command)",
        "  Example: !dir, !git status, !cargo test",
        "",
        "Keys:",
        "  Enter        — send message",
        "  Shift+Enter  — newline",
        "  PgUp/PgDown/🖱 — scroll chat",
        "  Up/Down      — input history / multi-line nav",
        copy_shortcut.as_str(),
        paste_shortcut.as_str(),
        cancel_shortcut.as_str(),
        "  Esc          — cancel generation",
        "  Y / n        — approve / deny shell command",
    ]
    .join("\n")
}
