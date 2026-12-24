//! Pasted content model — Claude Code style paste placeholders.
//!
//! When the user pastes multi-line text into the input area, the raw text is
//! **not** dumped into the editable input buffer (that would flood the input
//! line and — without bracketed paste — fire one submit per line). Instead:
//!
//! 1. The text is stored aside in a numbered [`PastedBlock`] inside
//!    [`PasteStore`].
//! 2. A compact placeholder like `[Pasted text #1 +11 lines]` is inserted
//!    into the input buffer at the cursor — the user can keep typing around
//!    it, and Backspace removes it atomically.
//! 3. [`PasteStore::expand_prompt`] reads placeholders in draft order. Image
//!    bytes stay out of text history, local commands and the visible transcript.
use loomis_core::{ContentBlock, Image, MessageContent};

// ── PastedContent ────────────────────────────────────────────────────────────────

/// The payload of one paste operation.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PastedContent {
    /// A validated clipboard, local or remote attachment.
    Image(Image),
    /// Plain text pasted from the clipboard.
    Text {
        /// The pasted text, newlines already normalized to `\n`.
        text: String,
        /// Number of logical lines (`text.lines().count()`), shown in the
        /// placeholder as `+N lines`.
        line_count: usize,
    },
}

// ── PastedBlock ──────────────────────────────────────────────────────────────────

/// One numbered paste block. The `id` is what the placeholder references:
/// `[Pasted text #<id> +N lines]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedBlock {
    /// 1-based sequence number, unique within a [`PasteStore`] session.
    pub id: usize,
    /// The pasted payload.
    pub content: PastedContent,
}

impl PastedBlock {
    /// Returns the compact placeholder that lives inline in the input
    /// buffer, e.g. `[Pasted text #1 +11 lines]`.
    ///
    /// The `+N lines` suffix is omitted for single-line pastes so the label
    /// stays short: `[Pasted text #2]`.
    pub fn placeholder(&self) -> String {
        match &self.content {
            PastedContent::Image(_) => format!("[Image #{}]", self.id),
            PastedContent::Text { line_count, .. } => {
                if *line_count > 1 {
                    format!("[Pasted text #{} +{} lines]", self.id, line_count)
                } else {
                    format!("[Pasted text #{}]", self.id)
                }
            }
        }
    }
}

// ── PasteStore ───────────────────────────────────────────────────────────────────

/// All paste blocks registered since the last submit.
///
/// The store is cleared after every submission so ids in a fresh input
/// always restart from 1, matching what the user sees in the placeholders.
#[derive(Debug, Default)]
pub struct PasteStore {
    /// Next id to hand out. Reset to 1 by [`PasteStore::clear`].
    next_id: usize,
    /// Registered blocks, in paste order.
    blocks: Vec<PastedBlock>,
}

impl PasteStore {
    /// Stage a validated image using the same atomic deletion rules as text.
    pub fn add_image(&mut self, image: Image) -> String {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let block = PastedBlock {
            id,
            content: PastedContent::Image(image),
        };
        let label = block.placeholder();
        self.blocks.push(block);
        label
    }

    /// Expand only placeholders present in the original input, so pasted text
    /// cannot recursively reference a private image. Preserve edited order.
    pub fn expand_prompt(&self, mut draft: &str) -> MessageContent {
        let labels: Vec<_> = self
            .blocks
            .iter()
            .map(|block| (block.placeholder(), &block.content))
            .collect();
        let mut blocks = Vec::new();
        let mut text = String::new();
        while let Some((offset, label, content)) = labels
            .iter()
            .filter_map(|(label, content)| {
                draft.find(label).map(|offset| (offset, label, *content))
            })
            .min_by_key(|entry| entry.0)
        {
            text.push_str(&draft[..offset]);
            match content {
                PastedContent::Text { text: pasted, .. } => text.push_str(pasted),
                PastedContent::Image(image) => {
                    if !text.is_empty() {
                        blocks.push(ContentBlock::text(std::mem::take(&mut text)));
                    }
                    blocks.push(ContentBlock::image(image.clone()));
                }
            }
            draft = &draft[offset + label.len()..];
        }
        text.push_str(draft);
        if blocks.is_empty() {
            return MessageContent::Text(text);
        }
        if !text.is_empty() {
            blocks.push(ContentBlock::text(text));
        }
        MessageContent::Blocks(blocks)
    }

    /// Registers a multi-line paste and returns the placeholder to insert
    /// into the input buffer.
    ///
    /// `text` must already be newline-normalized (see
    /// [`normalize_newlines`]); the line count is derived from it.
    pub fn add_text(&mut self, text: String) -> String {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let block = PastedBlock {
            id,
            content: PastedContent::Text {
                line_count: text.lines().count(),
                text,
            },
        };
        let placeholder = block.placeholder();
        self.blocks.push(block);
        placeholder
    }

    /// Returns the registered placeholder that `text` ends with, if any.
    ///
    /// Used by Backspace handling to delete a placeholder atomically
    /// instead of character-by-character.
    pub fn placeholder_suffix(&self, text: &str) -> Option<String> {
        self.blocks
            .iter()
            .map(PastedBlock::placeholder)
            .find(|placeholder| text.ends_with(placeholder.as_str()))
    }

    /// Removes the block whose placeholder matches, returning `true` when
    /// a block was actually removed.
    pub fn remove_by_placeholder(&mut self, placeholder: &str) -> bool {
        let before = self.blocks.len();
        self.blocks
            .retain(|block| block.placeholder() != placeholder);
        self.blocks.len() != before
    }

    /// Drops all blocks and restarts id numbering from 1.
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.next_id = 1;
    }

    /// Number of registered blocks — used by tests and diagnostics.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.blocks.len()
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────────────

/// Normalizes clipboard line endings to `\n`.
///
/// Bracketed paste delivers the clipboard verbatim; the three common
/// line-ending conventions must all be collapsed so the placeholder
/// logic (`contains('\n')`) recognizes the paste as multi-line:
///
/// | Source        | Line ending | Example        |
/// |---------------|-------------|----------------|
/// | Windows       | `\r\n`      | CRLF           |
/// | Old Mac OS    | `\r`        | CR             |
/// | Unix / macOS  | `\n`        | LF             |
///
/// The order matters: `\r\n` → `\n` first, then any remaining `\r` → `\n`.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

// ── Tests ────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_includes_line_count_for_multi_line_paste() {
        let mut store = PasteStore::default();
        let placeholder = store.add_text("alpha\nbeta\ngamma".to_string());
        assert_eq!(placeholder, "[Pasted text #1 +3 lines]");
    }

    #[test]
    fn placeholder_omits_line_count_for_single_line_paste() {
        let mut store = PasteStore::default();
        // add_text is normally only called for multi-line pastes, but the
        // label must stay correct if a caller passes single-line content.
        let placeholder = store.add_text("just one line".to_string());
        assert_eq!(placeholder, "[Pasted text #1]");
    }

    #[test]
    fn block_ids_increment_across_pastes() {
        let mut store = PasteStore::default();
        let first = store.add_text("a\nb".to_string());
        let second = store.add_text("c\nd".to_string());
        assert_eq!(first, "[Pasted text #1 +2 lines]");
        assert_eq!(second, "[Pasted text #2 +2 lines]");
    }

    #[test]
    fn expand_all_replaces_registered_placeholders() {
        let mut store = PasteStore::default();
        let placeholder = store.add_text("line one\nline two".to_string());
        let input = format!("please review:\n{placeholder}\nthanks");
        assert_eq!(
            store.expand_prompt(&input),
            "please review:\nline one\nline two\nthanks"
        );
    }

    #[test]
    fn expand_all_handles_multiple_blocks() {
        let mut store = PasteStore::default();
        let first = store.add_text("1\n2".to_string());
        let second = store.add_text("a\nb\nc".to_string());
        let input = format!("{first} then {second}");
        assert_eq!(store.expand_prompt(&input), "1\n2 then a\nb\nc");
    }

    #[test]
    fn expand_all_leaves_unregistered_literal_placeholders_untouched() {
        let store = PasteStore::default();
        // The user typed the placeholder text by hand; no block is
        // registered, so the text must pass through unchanged.
        let typed = "literal [Pasted text #1 +9 lines] typed by hand";
        assert_eq!(store.expand_prompt(typed), typed);
    }

    #[test]
    fn placeholder_suffix_matches_only_at_the_end() {
        let mut store = PasteStore::default();
        let placeholder = store.add_text("x\ny".to_string());

        let cursor_at_end = format!("prefix {placeholder}");
        assert_eq!(
            store.placeholder_suffix(&cursor_at_end),
            Some(placeholder.clone())
        );

        // Text after the placeholder means the cursor is not right behind
        // it — Backspace should delete a plain character instead.
        let cursor_not_at_end = format!("{placeholder} trailing");
        assert_eq!(store.placeholder_suffix(&cursor_not_at_end), None);
    }

    #[test]
    fn placeholder_suffix_ignores_partial_lookalikes() {
        let mut store = PasteStore::default();
        store.add_text("x\ny".to_string());
        // Same prefix but not the exact placeholder string.
        assert_eq!(store.placeholder_suffix("text [Pasted text #1"), None);
        assert_eq!(store.placeholder_suffix("[Pasted text #9 +2 lines]"), None);
    }

    #[test]
    fn remove_by_placeholder_removes_exactly_one_block() {
        let mut store = PasteStore::default();
        let first = store.add_text("a\nb".to_string());
        let second = store.add_text("c\nd".to_string());

        assert!(store.remove_by_placeholder(&first));
        assert_eq!(store.len(), 1);
        // Second removal of the same placeholder is a no-op.
        assert!(!store.remove_by_placeholder(&first));
        assert!(store.remove_by_placeholder(&second));
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn clear_restarts_id_numbering() {
        let mut store = PasteStore::default();
        store.add_text("a\nb".to_string());
        store.clear();
        assert_eq!(store.len(), 0);
        let placeholder = store.add_text("c\nd".to_string());
        assert_eq!(placeholder, "[Pasted text #1 +2 lines]");
    }

    #[test]
    fn normalize_newlines_converts_crlf_and_cr() {
        // Windows CRLF → LF
        assert_eq!(normalize_newlines("a\r\nb\r\nc"), "a\nb\nc");
        // Old Mac CR → LF
        assert_eq!(normalize_newlines("a\rb\rc"), "a\nb\nc");
        // Mixed CRLF + bare CR → all LF
        assert_eq!(normalize_newlines("a\r\nb\rc"), "a\nb\nc");
        // Unix LF passes through unchanged.
        assert_eq!(normalize_newlines("a\nb\nc"), "a\nb\nc");
    }
}
