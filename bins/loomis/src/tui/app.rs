//! Own terminal state and shared runtime handles. Event application and mouse
//! selection live in separate modules. Keyboard dispatch lives in [`super::input`].

mod events;
mod selection;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use loomis_core::{
    PlanModeState, RunMetrics, Runtime, SharedMemory, SkillRegistry, TodoItem, UiState,
};

use super::messages::{ChatMessage, SelectionState};
use super::paste::PasteStore;
use ratatui::layout::Rect;

// ── App ──────────────────────────────────────────────────────────────────────────

/// Mutable state owned by the TUI event loop.
///
/// All fields are updated synchronously during the render/keyboard/event cycle.
/// The `memory` field is a shared `Arc<RwLock<Memory>>` clone — read-only from
/// the TUI side (for `/stats`), written exclusively by the agent thread.
pub struct App {
    // ── Conversation ──
    pub messages: Vec<ChatMessage>,
    /// Cached line count per message, rebuilt each frame.
    /// Parallel to `messages`.
    pub line_counts: Vec<usize>,

    // ── Input ──
    pub input: String,
    /// Byte offset into `input`.
    pub input_cursor: usize,
    /// Multi-line pastes referenced by `[Pasted text #N …]` placeholders
    /// inside `input`. Cleared on every submit.
    pub paste_store: PasteStore,
    /// Visual rows scrolled out of view at the top of the input area when
    /// the input exceeds the allocated height (0 = first visual row shown).
    pub input_scroll_offset: usize,

    // ── Scrolling ──
    /// How many lines the user has scrolled up (0 = bottom).
    pub scroll_offset: usize,
    /// When `true`, new messages reset scroll to bottom.
    pub auto_scroll: bool,

    // ── Agent status ──
    pub streaming: bool,
    /// A result arrived, but the engine is still awaiting finish hooks.
    pub(super) finishing: bool,
    /// When the current agent run started — `Some` while streaming.
    /// Drives the elapsed-time readout in the status bar.
    pub run_started_at: Option<Instant>,
    /// Current spinner animation frame index, advanced by the event loop.
    pub spinner_frame: usize,
    /// Last time the spinner frame was advanced.
    pub last_spinner_tick: Instant,

    // ── Shared state ──
    pub model: String,
    pub memory: SharedMemory,
    pub tool_names: Vec<String>,
    /// Names of the registered subagent tools (definition names) — used
    /// to render subagent tool summaries in the chat area.
    pub subagent_names: HashSet<String>,
    /// Shared todo list — read-only from the TUI side (written by TodoTool).
    pub todos: Arc<RwLock<Vec<TodoItem>>>,
    /// Workspace root directory for `!` shell commands.
    pub workspace_root: PathBuf,

    // ── Input history ──
    pub history: Vec<String>,
    /// `Some(idx)` while navigating history; `None` when at the current draft.
    pub history_index: Option<usize>,
    /// Saved copy of the in-progress input before history navigation started.
    pub(super) draft_input: String,

    // ── Thread picker overlay ──
    pub thread_picker: Option<super::messages::ThreadPicker>,

    // ── Slash-command completion ──
    /// Active completion popup state — `Some` while the input starts with
    /// `/` and at least one command matches the typed prefix.
    pub slash_completion: Option<super::messages::SlashCompletionState>,
    /// Set when the user dismisses the popup with Esc; suppresses
    /// re-activation until the filter text changes (Backspace) or the
    /// input is cleared.
    pub slash_dismissed: bool,

    // ── Help overlay ──
    /// `true` while the help overlay is shown; all keys are swallowed
    /// except the dismiss keys.
    pub show_help: bool,

    // ── Conversation auto-save ──
    /// Thread name for auto-save, set from the first user message.
    /// `None` until the first message after app start or `/new`.
    pub conversation_title: Option<String>,

    // ── Intervention UI state ──
    /// Index of the currently highlighted option while an intervention
    /// prompt is pending. `None` when no intervention is active.
    pub intervene_selection: Option<usize>,
    /// True while editing a response to a text-input option.
    pub intervene_text_mode: bool,
    /// Saved input buffer before entering custom-text mode, restored on
    /// submit or cancel.
    pub intervene_saved_input: String,
    /// Saved cursor position before entering custom-text mode.
    pub intervene_saved_cursor: usize,

    // ── Exit signal ──
    pub should_quit: bool,

    // ── Text selection ──
    /// Current mouse-drag text selection, if any.
    pub selection: Option<SelectionState>,
    /// Cached chat area rect — set each frame in [`super::ui::draw`].
    pub chat_area: Rect,
    /// Total number of wrapped rendered lines — set each frame.
    pub total_rendered_lines: usize,
    /// Number of visible rows inside the chat border — set each frame.
    pub visible_chat_height: usize,
    /// Plain text of each wrapped chat line — rebuilt each frame by
    /// `ui::draw_chat`. Selection copy slices these strings by
    /// display column, so what lands on the clipboard is exactly what was
    /// highlighted on screen.
    pub rendered_chat_lines: Vec<String>,

    // ── Observability ──
    /// Confirmed run counters for the frontend.
    pub run_metrics: Arc<RunMetrics>,

    // ── Plan mode ──
    /// Shared plan-mode toggle between TUI and `PlanModeHook`.
    pub plan_mode: Arc<PlanModeState>,

    // ── Skills ──
    /// Discovered skills — read-only after startup, used by `/skill` command.
    pub skill_registry: Arc<SkillRegistry>,

    // ── Runtime ──
    /// Handle to the agent runtime — slash commands and `!command`
    /// classification delegate to its façade methods.
    pub runtime: Runtime,
    /// A `!command` awaiting y/n confirmation (policy: RequiresApproval).
    pub pending_shell_confirm: Option<String>,

    // ── Retry ──
    /// The last input submitted to the agent — enables Ctrl+R retry
    /// after a failed run (Nielsen #9: recover from errors).
    pub last_submitted_input: Option<loomis_core::MessageContent>,
    /// First pending display fragment, including provisional tool announcements.
    pub(super) pending_output: Option<usize>,
}

impl App {
    /// Creates a fresh app with a welcome system message.
    ///
    /// Takes the runtime's per-frame [`UiState`] (cheap Arc clones) and
    /// destructures it into the flat fields below; `model` is passed
    /// separately because the status bar owns its display copy.
    pub fn new(
        model: impl Into<String>,
        workspace_root: PathBuf,
        state: UiState,
        runtime: Runtime,
    ) -> Self {
        let model = model.into();
        let UiState {
            memory,
            tool_names,
            subagent_names,
            todos,
            run_metrics,
            plan_mode,
            skill_registry,
            ..
        } = state;
        Self {
            messages: vec![ChatMessage::Welcome {
                model: model.clone(),
                workspace: workspace_root.display().to_string(),
            }],
            line_counts: vec![1],
            input: String::new(),
            input_cursor: 0,
            paste_store: PasteStore::default(),
            input_scroll_offset: 0,
            scroll_offset: 0,
            auto_scroll: true,
            streaming: false,
            finishing: false,
            run_started_at: None,
            spinner_frame: 0,
            last_spinner_tick: Instant::now(),
            model,
            memory,
            tool_names,
            subagent_names: subagent_names.into_iter().collect(),
            todos,
            workspace_root,
            history: Vec::new(),
            history_index: None,
            draft_input: String::new(),
            thread_picker: None,
            slash_completion: None,
            slash_dismissed: false,
            show_help: false,
            conversation_title: None,
            intervene_selection: None,
            intervene_text_mode: false,
            intervene_saved_input: String::new(),
            intervene_saved_cursor: 0,
            should_quit: false,
            selection: None,
            chat_area: Rect::default(),
            total_rendered_lines: 0,
            visible_chat_height: 0,
            rendered_chat_lines: Vec::new(),
            run_metrics,
            plan_mode,
            skill_registry,
            runtime,
            pending_shell_confirm: None,
            last_submitted_input: None,
            pending_output: None,
        }
    }
}
