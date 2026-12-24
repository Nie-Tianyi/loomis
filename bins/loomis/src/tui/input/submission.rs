//! Consume a draft once and route it using its literal command prefix.
//! Only history, prompts and hints receive expanded paste blocks.

use super::{App, ChatMessage, KeyCode, KeyEvent, RuntimeCommand};
use loomis_core::CommandVerdict;

impl App {
    /// Commit a draft, returning a command only when the driver needs work.
    pub(super) fn submit_draft(&mut self) -> Option<RuntimeCommand> {
        self.slash_completion = None;
        self.slash_dismissed = false;
        if self.stage_image_command() {
            return None;
        }
        let prompt = self.paste_store.expand_prompt(self.input.trim());
        if let Some(blocks) = prompt.as_blocks() {
            // Leave space for JSON framing and escaped text in the 16 MiB store.
            if prompt.byte_len() > 15 * 1024 * 1024
                || blocks
                    .iter()
                    .filter(|b| matches!(b, loomis_core::ContentBlock::Image(_)))
                    .count()
                    > 600
            {
                self.show_notice(
                    "Draft exceeds 15 MiB or 600 images. Remove images or use URLs.".into(),
                );
                return None;
            }
            self.input.clear();
            self.input_cursor = 0;
            self.paste_store.clear();
            self.history_index = None;
            self.draft_input.clear();
            // Image drafts are always ordinary user input, never shell or slash commands.
            if self.streaming {
                self.show_user_message(prompt.text_preview().into_owned());
                self.runtime.inject_hint(prompt);
                return None;
            }
            return Some(self.start_prompt(prompt));
        }
        self.input_cursor = 0;
        let draft = std::mem::take(&mut self.input);
        let raw = draft.trim();
        let expanded = prompt.text_preview().into_owned();
        self.paste_store.clear();
        if expanded.trim().is_empty() {
            return None;
        }

        self.history.push(expanded.clone());
        self.history_index = None;
        self.draft_input.clear();
        self.auto_scroll = true;

        // Local commands can queue during a run. A doubled bang is text.
        if let Some(command) = raw.strip_prefix('!').filter(|tail| !tail.starts_with('!')) {
            return self.submit_shell(command.trim().to_owned());
        }
        if self.streaming {
            // The driver inserts hints only after pending tool results.
            self.runtime.inject_hint(expanded.clone().into());
            self.show_user_message(expanded);
            return None;
        }
        if raw.starts_with('/') {
            return self.dispatch_slash(raw, expanded);
        }
        Some(self.start_prompt(expanded))
    }

    /// Display a submitted prompt or hint and follow the newest output.
    fn show_user_message(&mut self, content: String) {
        self.messages.push(ChatMessage::User {
            content,
            timestamp: ChatMessage::now_timestamp(),
        });
        self.auto_scroll = true;
        self.scroll_offset = 0;
    }

    /// Start a retryable prompt without modifying history or the current draft.
    pub(super) fn start_prompt(
        &mut self,
        prompt: impl Into<loomis_core::MessageContent>,
    ) -> RuntimeCommand {
        let prompt = prompt.into();
        self.show_user_message(prompt.text_preview().into_owned());
        self.streaming = true;
        self.last_submitted_input = Some(prompt.clone());
        RuntimeCommand::RunAgent(prompt)
    }

    /// Return only approved shell work. Keep unconfirmed commands in the UI.
    fn submit_shell(&mut self, command: String) -> Option<RuntimeCommand> {
        if command.is_empty() {
            self.messages.push(ChatMessage::System {
                content:
                    "Usage: !<command> — runs a shell command and shares output with the agent."
                        .into(),
                timestamp: ChatMessage::now_timestamp(),
            });
            return None;
        }
        match self.runtime.classify_shell(&command) {
            CommandVerdict::AutoApproved => Some(RuntimeCommand::RunShell(command)),
            CommandVerdict::Blocked { reason } => {
                self.messages.push(ChatMessage::Error {
                    content: format!("Blocked by sandbox policy: {reason}"),
                    timestamp: ChatMessage::now_timestamp(),
                });
                None
            }
            CommandVerdict::RequiresApproval => {
                self.messages.push(ChatMessage::System {
                    content: format!("Run shell command `!{command}`? (y/n)"),
                    timestamp: ChatMessage::now_timestamp(),
                });
                self.pending_shell_confirm = Some(command);
                None
            }
        }
    }
    /// Key handling while a `!command` is awaiting y/n confirmation.
    ///
    /// `y`/`Enter` executes, `n`/`Esc` cancels; everything else is
    /// swallowed so the confirmation can't be bypassed accidentally.
    pub(super) fn handle_shell_confirm_key(&mut self, key: KeyEvent) -> Option<RuntimeCommand> {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let cmd = self.pending_shell_confirm.take()?;
                self.auto_scroll = true;
                Some(RuntimeCommand::RunShell(cmd))
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                let cmd = self.pending_shell_confirm.take()?;
                self.messages.push(ChatMessage::System {
                    content: format!("Shell command cancelled: !{cmd}"),
                    timestamp: ChatMessage::now_timestamp(),
                });
                None
            }
            _ => None,
        }
    }
}
