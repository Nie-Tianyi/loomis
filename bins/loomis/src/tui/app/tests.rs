//! Exercise terminal actions against the runtime test fixture.
use super::events::improve_error_message;
use super::selection::slice_by_display_columns;
use super::*;
use crate::tui::messages::{AssistantStatus, ToolCallState};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use loomis_core::RuntimeCommand;
use loomis_core::{AgentEvent, CallOrigin};

/// Replay mixed-width edits through the real key handler and incremental
/// renderer. Only the terminal cursor should mark the insertion point.
#[test]
fn mixed_width_deletions_leave_no_cursor_background() -> Result<(), Box<dyn std::error::Error>> {
    use ratatui::{Terminal, backend::TestBackend, layout::Position, style::Color};

    // Keep one terminal across frames so each deletion uses the previous diff.
    let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
    let mut app = make_app();
    app.input = "J中a文b".into();
    app.input_cursor = app.input.len();
    terminal.draw(|frame| crate::tui::ui::draw(frame, &mut app))?;

    // Column three follows the border and prompt. Wide glyphs use two cells.
    for (key, expected, column) in [
        (KeyCode::Backspace, "J中a文", 9),
        (KeyCode::Backspace, "J中a", 7),
        (KeyCode::Left, "J中a", 6),
        (KeyCode::Backspace, "Ja", 4),
        (KeyCode::Delete, "J", 4),
        (KeyCode::Char('界'), "J界", 6),
        (KeyCode::Left, "J界", 4),
        (KeyCode::Delete, "J", 4),
        (KeyCode::Backspace, "", 3),
    ] {
        assert!(
            app.handle_key(KeyEvent::new(key, KeyModifiers::NONE))
                .is_none()
        );
        assert_eq!(app.input, expected);
        terminal.draw(|frame| crate::tui::ui::draw(frame, &mut app))?;
        assert_eq!(terminal.get_cursor_position()?, Position::new(column, 19));
        let buffer = terminal.backend().buffer();
        for x in 3..12 {
            assert_eq!(buffer[(x, 19)].bg, Color::Reset, "{expected:?} at {x}");
            if x >= 3 + unicode_width::UnicodeWidthStr::width(expected) as u16 {
                assert_eq!(buffer[(x, 19)].symbol(), " ");
            }
        }
    }
    Ok(())
}

fn ts() -> String {
    "00:00:00".into()
}

/// Shared per-process test workspace. A real `Runtime` writes `.loomis/`
/// artifacts (thread marker, saved threads) into it, so it must outlive
/// every `App` built against it.
fn test_workspace() -> &'static PathBuf {
    static WORKSPACE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    WORKSPACE.get_or_init(|| tempfile::tempdir().expect("test tempdir").keep())
}

fn make_app() -> App {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(Runtime::build(loomis_core::CoreConfig::new(
            "test-key",
            test_workspace(),
        )))
        .expect("runtime builds in tests");
    let ui = runtime.ui();
    App::new("test-model", test_workspace().clone(), ui, runtime)
}

/// Enter follows the option type even when the labels suggest the opposite.
#[test]
fn intervention_input_depends_on_type_not_punctuation() {
    use loomis_core::InterventionOption::{Choice, TextInput};
    let mut app = make_app();
    app.messages.push(ChatMessage::Intervene {
        request_id: "test".into(),
        title: "Question".into(),
        description: String::new(),
        options: vec![TextInput("Explain".into()), Choice("Wait…".into())],
        responded: false,
        chosen: None,
        custom_text: None,
        timestamp: String::new(),
    });
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.handle_key(enter).is_none());
    assert!(app.intervene_text_mode);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(app.handle_key(enter).is_some());
    assert!(!app.intervene_text_mode);
}

// ── apply_event ─────────────────────────────────────────────

#[test]
fn finish_hooks_hold_drafts_until_done() {
    for result in [
        AgentEvent::RunCompleted {
            answer: "done".into(),
        },
        AgentEvent::RunFailed {
            error: "failed".into(),
        },
    ] {
        let mut app = make_app();
        app.apply_event(AgentEvent::RunStarted {
            run_id: loomis_core::RunId::fresh(),
            session_id: "s".into(),
            user_input: "hi".into(),
        });
        app.apply_event(result);
        app.input = "hello".into();
        app.input_cursor = 5;
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.streaming);
        assert!(app.handle_key(enter).is_none());
        assert_eq!(app.input, "hello");
        app.apply_event(AgentEvent::Done);
        assert!(
            matches!(app.handle_key(enter), Some(RuntimeCommand::RunAgent(text)) if text=="hello")
        );
    }
}

#[test]
fn test_spinner_run_lifecycle() {
    let mut app = make_app();
    assert!(app.run_started_at.is_none());

    app.apply_event(AgentEvent::RunStarted {
        run_id: loomis_core::RunId::fresh(),
        session_id: "s1".into(),
        user_input: "hi".into(),
    });
    assert!(app.run_started_at.is_some());
    assert!(app.streaming);

    app.apply_event(AgentEvent::RunCompleted {
        answer: "done".into(),
    });
    assert!(app.run_started_at.is_none());

    // Failed run also clears the timer.
    app.apply_event(AgentEvent::RunStarted {
        run_id: loomis_core::RunId::fresh(),
        session_id: "s2".into(),
        user_input: "hi".into(),
    });
    assert!(app.run_started_at.is_some());
    app.apply_event(AgentEvent::RunFailed {
        error: "boom".into(),
    });
    assert!(app.run_started_at.is_none());

    // Done sentinel clears it too.
    app.apply_event(AgentEvent::RunStarted {
        run_id: loomis_core::RunId::fresh(),
        session_id: "s3".into(),
        user_input: "hi".into(),
    });
    app.apply_event(AgentEvent::Done);
    assert!(app.run_started_at.is_none());
    assert!(!app.streaming);
}

#[test]
fn test_apply_token_creates_assistant() {
    let mut app = make_app();
    // clear the welcome message for clean test state
    app.messages.clear();
    app.apply_event(AgentEvent::Token("Hello".into()));
    assert_eq!(app.messages.len(), 1);
    match &app.messages[0] {
        ChatMessage::Assistant { content, .. } => assert_eq!(content, "Hello"),
        other => panic!("expected Assistant, got {other:?}"),
    }
}

#[test]
fn test_apply_token_appends_to_last_assistant() {
    let mut app = make_app();
    app.messages.clear();
    app.apply_event(AgentEvent::Token("Hel".into()));
    app.apply_event(AgentEvent::Token("lo".into()));
    assert_eq!(app.messages.len(), 1);
    match &app.messages[0] {
        ChatMessage::Assistant { content, .. } => assert_eq!(content, "Hello"),
        other => panic!("expected Assistant, got {other:?}"),
    }
}

#[test]
fn test_apply_token_new_assistant_after_tool_call() {
    let mut app = make_app();
    app.messages.clear();
    app.apply_event(AgentEvent::Token("Before".into()));
    app.apply_event(AgentEvent::ToolCall {
        id: "t1".into(),
        name: "echo".into(),
        arguments: r#"{"x":1}"#.into(),
        origin: CallOrigin::Llm,
    });
    app.apply_event(AgentEvent::ToolSuccessful {
        id: "t1".into(),
        name: "echo".into(),
        output: "ok".into(),
    });
    // New token after tool result creates a fresh Assistant message
    app.apply_event(AgentEvent::Token("After".into()));

    assert_eq!(app.messages.len(), 3); // Before, ToolCall, After
    match &app.messages[0] {
        ChatMessage::Assistant { content, .. } => assert_eq!(content, "Before"),
        other => panic!("expected Assistant, got {other:?}"),
    }
    match &app.messages[2] {
        ChatMessage::Assistant { content, .. } => assert_eq!(content, "After"),
        other => panic!("expected Assistant, got {other:?}"),
    }
}

#[test]
fn test_apply_done_sets_streaming_false() {
    let mut app = make_app();
    app.streaming = true;
    app.apply_event(AgentEvent::Done);
    assert!(!app.streaming);
}

#[test]
fn test_apply_tool_call_lifecycle() {
    let mut app = make_app();
    app.messages.clear();
    app.apply_event(AgentEvent::ToolCall {
        id: "abc".into(),
        name: "ls".into(),
        arguments: r#"{"path":"."}"#.into(),
        origin: CallOrigin::Llm,
    });
    app.apply_event(AgentEvent::ToolSuccessful {
        id: "abc".into(),
        name: "ls".into(),
        output: "src/\nCargo.toml".into(),
    });

    assert_eq!(app.messages.len(), 1);
    match &app.messages[0] {
        ChatMessage::ToolCall {
            id,
            name,
            args,
            state,
            ..
        } => {
            assert_eq!(id, "abc");
            assert_eq!(name, "ls");
            assert_eq!(args, r#"{"path":"."}"#);
            match state {
                ToolCallState::Complete(out) => assert_eq!(out, "src/\nCargo.toml"),
                ToolCallState::Running => panic!("expected Complete"),
                ToolCallState::Error(_) => panic!("expected Complete, got Error"),
                ToolCallState::Rejected(_) => panic!("expected Complete, got Rejected"),
            }
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

#[test]
fn test_apply_reasoning_token() {
    let mut app = make_app();
    app.messages.clear();
    app.apply_event(AgentEvent::ReasoningToken("Hmm, ".into()));
    app.apply_event(AgentEvent::ReasoningToken("let me think...".into()));
    assert_eq!(app.messages.len(), 1);
    match &app.messages[0] {
        ChatMessage::Reasoning { content, .. } => {
            assert_eq!(content, "Hmm, let me think...");
        }
        other => panic!("expected Reasoning, got {other:?}"),
    }
}

// ── handle_key ──────────────────────────────────────────────

#[test]
fn test_slash_exit_returns_exit_command() {
    let mut app = make_app();
    app.input = "/exit".into();
    app.input_cursor = 5;

    let result = submit_via_enter(&mut app);
    assert!(matches!(result, Some(RuntimeCommand::Shutdown)));
    assert!(app.should_quit);
}

/// Simulate the driver's first notice and a subsequent empty session
/// switch. Only startup should show the configured model and workspace.
#[test]
fn empty_startup_keeps_welcome_until_session_switch() {
    let mut app = make_app();
    app.apply_session_notice(loomis_core::SessionNotice::Opened("first".into()));
    assert!(matches!(
        app.messages.as_slice(),
        [ChatMessage::Welcome { model, workspace }]
            if model == "test-model" && workspace == &test_workspace().display().to_string()
    ));

    app.apply_session_notice(loomis_core::SessionNotice::Opened("second".into()));
    assert!(matches!(
        app.messages.as_slice(),
        [ChatMessage::System { content, .. }] if content.contains("second")
    ));
}

/// Replay startup ordering and ensure diagnostics stay out of later sessions.
#[test]
fn startup_diagnostic_follows_banner_and_is_not_replayed() {
    use loomis_core::SessionNotice;
    let mut app = make_app();
    app.apply_session_notice(SessionNotice::Opened("first".into()));
    app.apply_session_notice(SessionNotice::StartupDiagnostic("Skill warning".into()));
    assert!(matches!(app.messages.as_slice(),
        [ChatMessage::Welcome { .. }, ChatMessage::System { content, .. }] if content == "Skill warning"));
    app.apply_session_notice(SessionNotice::Opened("second".into()));
    assert!(matches!(app.messages.as_slice(),
        [ChatMessage::System { content, .. }] if content.contains("second")));
}

#[test]
fn test_slash_new_returns_clear_command() {
    let mut app = make_app();
    app.messages.push(ChatMessage::User {
        content: "old".into(),
        timestamp: ts(),
    });
    app.input = "/new".into();
    app.input_cursor = 4;

    let result = submit_via_enter(&mut app);
    assert!(matches!(result, Some(RuntimeCommand::ClearConversation)));
    // Keep the old display until creation and synchronization succeed.
    assert!(matches!(app.messages.last(),Some(ChatMessage::User{content,..}) if content=="old"));
    app.apply_session_notice(loomis_core::SessionNotice::Opened("next".into()));
    assert_eq!(app.messages.len(), 1);
    assert!(matches!(&app.messages[0],ChatMessage::System{content,..} if content.contains("next")));
}

#[test]
fn test_slash_stats_returns_none() {
    let mut app = make_app();
    app.input = "/stats".into();
    app.input_cursor = 6;

    let result = submit_via_enter(&mut app);
    assert!(result.is_none()); // handled locally
    // welcome message + stats response
    assert_eq!(app.messages.len(), 2);
    match &app.messages[1] {
        ChatMessage::System { content, .. } => {
            assert!(content.contains("Messages"));
        }
        other => panic!("expected System, got {other:?}"),
    }
}

#[test]
fn test_slash_plan_with_text_activates_and_runs_agent() {
    let mut app = make_app();
    app.input = "/plan 帮我出份计划".into();
    app.input_cursor = app.input.len();

    let result = submit_via_enter(&mut app);
    // Trailing text must still be recognized as the /plan command: plan
    // mode is activated and the text is forwarded to the agent.
    assert!(
        app.plan_mode
            .active
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    match result {
        Some(RuntimeCommand::RunAgent(msg)) => assert_eq!(msg, "帮我出份计划"),
        other => panic!("expected RunAgent, got {other:?}"),
    }
}

#[test]
fn test_slash_plan_bare_still_toggles() {
    let mut app = make_app();
    app.input = "/plan".into();
    app.input_cursor = 5;
    assert!(submit_via_enter(&mut app).is_none());
    assert!(
        app.plan_mode
            .active
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    app.input = "/plan".into();
    app.input_cursor = 5;
    assert!(submit_via_enter(&mut app).is_none());
    assert!(
        !app.plan_mode
            .active
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

#[test]
fn test_slash_init_with_text_appends_instruction() {
    let mut app = make_app();
    app.input = "/init 记得带上日志".into();
    app.input_cursor = app.input.len();

    let result = submit_via_enter(&mut app);
    match result {
        Some(RuntimeCommand::RunAgent(prompt)) => {
            assert!(prompt.text_preview().contains("INIT MODE"));
            assert!(prompt.text_preview().contains("记得带上日志"));
        }
        other => panic!("expected RunAgent, got {other:?}"),
    }
}

#[test]
fn test_normal_message_returns_run_agent() {
    let mut app = make_app();
    app.input = "hello".into();
    app.input_cursor = 5;

    let result = submit_via_enter(&mut app);
    assert!(matches!(result, Some(RuntimeCommand::RunAgent(msg)) if msg == "hello"));
    assert!(app.streaming);
    // Input cleared
    assert!(app.input.is_empty());
    assert_eq!(app.input_cursor, 0);
    // welcome message + user message
    assert_eq!(app.messages.len(), 2);
    match &app.messages[1] {
        ChatMessage::User { content, .. } => assert_eq!(content, "hello"),
        other => panic!("expected User, got {other:?}"),
    }
}

#[test]
fn test_ctrl_c_while_streaming_cancels() {
    let mut app = make_app();
    app.streaming = true;
    let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let result = app.handle_key(key);
    assert!(matches!(result, Some(RuntimeCommand::CancelGeneration)));
    assert!(!app.streaming);
}

#[test]
fn test_ctrl_c_while_idle_shows_hint_instead_of_exiting() {
    let mut app = make_app();
    let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let result = app.handle_key(key);
    // Nielsen #4: Ctrl+C means copy/cancel everywhere — never "quit".
    assert!(result.is_none());
    assert!(!app.should_quit);
    match app.messages.last() {
        Some(ChatMessage::System { content, .. }) => {
            assert!(content.contains("Ctrl+D"));
        }
        other => panic!("expected System hint, got {other:?}"),
    }
}

#[test]
fn test_ctrl_d_while_idle_exits() {
    let mut app = make_app();
    let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let result = app.handle_key(key);
    assert!(matches!(result, Some(RuntimeCommand::Shutdown)));
    assert!(app.should_quit);
}

#[test]
fn test_esc_while_streaming_cancels() {
    let mut app = make_app();
    app.streaming = true;
    let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let result = app.handle_key(key);
    assert!(matches!(result, Some(RuntimeCommand::CancelGeneration)));
    assert!(!app.streaming);
}

#[test]
fn test_input_scroll_offset_follows_cursor() {
    let mut app = make_app();
    // Cursor rows within the visible window → no scrolling.
    app.update_input_scroll_offset(0, 15);
    assert_eq!(app.input_scroll_offset, 0);
    app.update_input_scroll_offset(14, 15);
    assert_eq!(app.input_scroll_offset, 0);
    // Cursor past the bottom → scroll down to keep it visible.
    app.update_input_scroll_offset(20, 15);
    assert_eq!(app.input_scroll_offset, 6);
    // Cursor above the window → scroll back up.
    app.update_input_scroll_offset(3, 15);
    assert_eq!(app.input_scroll_offset, 3);
}

// ── Slash completion ────────────────────────────────────────

fn type_str(app: &mut App, s: &str) {
    for c in s.chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
}

#[test]
fn test_slash_completion_activates_on_slash() {
    let mut app = make_app();
    type_str(&mut app, "/");
    let sc = app.slash_completion.as_ref().expect("popup should open");
    assert_eq!(sc.matches.len(), crate::tui::messages::SLASH_COMMANDS.len());
    assert_eq!(sc.selected, 0);
}

#[test]
fn test_slash_completion_filters_by_prefix() {
    let mut app = make_app();
    type_str(&mut app, "/s");
    let sc = app
        .slash_completion
        .as_ref()
        .expect("popup should stay open");
    let names: Vec<&str> = sc.matches.iter().map(|c| c.name).collect();
    assert!(names.contains(&"save"));
    assert!(names.contains(&"stats"));
    assert!(names.contains(&"skill"));
    assert!(!names.contains(&"exit"));
}

#[test]
fn test_slash_completion_tab_accepts() {
    let mut app = make_app();
    type_str(&mut app, "/exi");
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.input, "/exit ");
    assert!(app.slash_completion.is_none());
}

#[test]
fn test_slash_completion_arrow_navigation() {
    let mut app = make_app();
    type_str(&mut app, "/");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.slash_completion.as_ref().unwrap().selected, 1);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.slash_completion.as_ref().unwrap().selected, 0);
    // Up at the top stays put (no wrap).
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.slash_completion.as_ref().unwrap().selected, 0);
}

#[test]
fn test_slash_completion_esc_dismisses_until_text_changes() {
    let mut app = make_app();
    type_str(&mut app, "/");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.slash_completion.is_none());
    assert!(app.slash_dismissed);
    // Typing more does not reopen the popup.
    type_str(&mut app, "ex");
    assert!(app.slash_completion.is_none());
    // Backspace signals a fresh session — typing reopens it.
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert!(!app.slash_dismissed);
    type_str(&mut app, "x");
    assert!(app.slash_completion.is_some());
}

#[test]
fn test_slash_completion_enter_submits_argless_command() {
    let mut app = make_app();
    type_str(&mut app, "/exi");
    let result = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(result, Some(RuntimeCommand::Shutdown)));
    assert!(app.should_quit);
}

#[test]
fn test_slash_completion_enter_only_accepts_command_with_args() {
    let mut app = make_app();
    type_str(&mut app, "/rena");
    let result = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    // `/rename <title>` requires an argument — accepted, not submitted.
    assert!(result.is_none());
    assert_eq!(app.input, "/rename ");
    assert!(app.slash_completion.is_none());
}

#[test]
fn test_slash_completion_closes_on_no_match() {
    let mut app = make_app();
    type_str(&mut app, "/zzz");
    assert!(app.slash_completion.is_none());
}

#[test]
fn test_slash_completion_not_in_streaming() {
    let mut app = make_app();
    app.streaming = true;
    type_str(&mut app, "/st");
    assert!(app.slash_completion.is_none());
}

// ── Help overlay ────────────────────────────────────────────

#[test]
fn test_help_opens_on_question_mark_when_idle() {
    let mut app = make_app();
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(app.show_help);
    assert!(app.input.is_empty()); // '?' was not inserted
}

#[test]
fn test_help_question_mark_inserts_when_input_nonempty() {
    let mut app = make_app();
    type_str(&mut app, "what");
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(!app.show_help);
    assert_eq!(app.input, "what?");
}

#[test]
fn test_help_not_opened_while_streaming() {
    let mut app = make_app();
    app.streaming = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(!app.show_help);
    assert_eq!(app.input, "?");
}

#[test]
fn test_help_dismiss_and_swallow() {
    let mut app = make_app();
    app.show_help = true;
    // Unrelated keys are swallowed, help stays open.
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(app.show_help);
    assert!(app.input.is_empty());
    // Esc closes.
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.show_help);
}

#[test]
fn test_help_f1_toggles() {
    let mut app = make_app();
    app.handle_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
    assert!(app.show_help);
    app.handle_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
    assert!(!app.show_help);
}

// ── Shell confirmation (ShellFilter integration) ────────────

#[test]
fn test_bang_auto_approved_runs_directly() {
    let mut app = make_app();
    app.input = "!echo hello".into();
    app.input_cursor = app.input.len();
    let result = submit_via_enter(&mut app);
    assert!(matches!(result, Some(RuntimeCommand::RunShell(cmd)) if cmd == "echo hello"));
    assert!(app.pending_shell_confirm.is_none());
}

#[test]
fn test_bang_blocked_is_rejected_with_reason() {
    let mut app = make_app();
    app.input = "!sudo rm -rf /".into();
    app.input_cursor = app.input.len();
    let result = submit_via_enter(&mut app);
    assert!(result.is_none());
    assert!(app.pending_shell_confirm.is_none());
    match app.messages.last() {
        Some(ChatMessage::Error { content, .. }) => {
            assert!(content.contains("Blocked by sandbox policy"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn test_bang_requires_approval_enters_confirm_mode() {
    let mut app = make_app();
    app.input = "!curl https://example.com".into();
    app.input_cursor = app.input.len();
    let result = submit_via_enter(&mut app);
    assert!(result.is_none());
    assert_eq!(
        app.pending_shell_confirm.as_deref(),
        Some("curl https://example.com")
    );
}

#[test]
fn test_shell_confirm_y_executes() {
    let mut app = make_app();
    app.pending_shell_confirm = Some("curl https://example.com".into());
    let result = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(
        matches!(result, Some(RuntimeCommand::RunShell(cmd)) if cmd == "curl https://example.com")
    );
    assert!(app.pending_shell_confirm.is_none());
}

#[test]
fn test_shell_confirm_n_cancels() {
    let mut app = make_app();
    app.pending_shell_confirm = Some("curl https://example.com".into());
    let result = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert!(result.is_none());
    assert!(app.pending_shell_confirm.is_none());
    match app.messages.last() {
        Some(ChatMessage::System { content, .. }) => {
            assert!(content.contains("cancelled"));
        }
        other => panic!("expected System, got {other:?}"),
    }
}

#[test]
fn test_shell_confirm_swallows_other_keys() {
    let mut app = make_app();
    app.pending_shell_confirm = Some("curl https://example.com".into());
    let result = app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(result.is_none());
    assert!(app.pending_shell_confirm.is_some()); // still pending
}

// ── Ctrl+R retry ────────────────────────────────────────────

#[test]
fn test_ctrl_r_retries_last_submission() {
    let mut app = make_app();
    app.input = "hello agent".into();
    app.input_cursor = app.input.len();
    let result = submit_via_enter(&mut app);
    assert!(matches!(result, Some(RuntimeCommand::RunAgent(_))));
    assert_eq!(
        app.last_submitted_input
            .as_ref()
            .and_then(loomis_core::MessageContent::as_text),
        Some("hello agent")
    );

    // Simulate the run ending (failed), then retry.
    app.streaming = false;
    let msg_count_before = app.messages.len();
    let result = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(matches!(result, Some(RuntimeCommand::RunAgent(m)) if m == "hello agent"));
    assert!(app.streaming);
    assert_eq!(app.messages.len(), msg_count_before + 1); // user msg re-shown
}

#[test]
fn test_ctrl_r_without_last_submission_is_noop() {
    let mut app = make_app();
    let result = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(result.is_none());
    assert!(!app.streaming);
}

#[test]
fn test_ctrl_r_ignored_while_streaming() {
    let mut app = make_app();
    app.last_submitted_input = Some("hello".into());
    app.streaming = true;
    let result = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(result.is_none());
}

// ── Error message hints ─────────────────────────────────────

#[test]
fn test_improve_error_message_api_key() {
    let out = improve_error_message("HTTP 401 Unauthorized");
    assert!(out.contains("DEEPSEEK_API"));
}

#[test]
fn test_improve_error_message_timeout() {
    let out = improve_error_message("request timed out after 30s");
    assert!(out.contains("network"));
}

#[test]
fn test_improve_error_message_rate_limit() {
    let out = improve_error_message("429 Too Many Requests: rate limit exceeded");
    assert!(out.contains("wait"));
}

#[test]
fn test_improve_error_message_passthrough() {
    let out = improve_error_message("something completely unexpected");
    assert_eq!(out, "something completely unexpected");
}

#[test]
fn completion_error_hints_preserve_unknown_reasons() {
    for (error, hint) in [
        ("response filtered by provider", "rephrasing"),
        ("invalid stream finish reason: ContentFilter", "rephrasing"),
        (
            "provider error: insufficient system resources",
            "retry later",
        ),
        (
            "invalid stream finish reason: InsufficientSystemResource",
            "retry later",
        ),
        ("invalid stream finish reason: Length", "truncated"),
        ("invalid finish reason: Length", "truncated"),
        ("invalid finish reason: ToolCalls", "invalid tool call"),
        ("invalid tool call at index 1: missing id", "No tools"),
        ("response missing finish_reason", "incomplete"),
        ("invalid finish reason: Other(\"future\")", "future"),
    ] {
        assert!(improve_error_message(error).contains(hint), "{error}");
    }
}

#[test]
fn interrupted_output_is_scoped_to_current_step_and_retry() {
    use AssistantStatus::*;
    let mut app = make_app();
    app.messages.clear();
    app.apply_event(AgentEvent::Token("previous".into()));
    app.apply_event(AgentEvent::RunCompleted {
        answer: "previous".into(),
    });
    app.apply_event(AgentEvent::Done);
    app.apply_event(AgentEvent::Token("before tool".into()));
    app.apply_event(AgentEvent::ToolCall {
        id: "1".into(),
        name: "echo".into(),
        arguments: "{}".into(),
        origin: CallOrigin::Llm,
    });
    app.apply_event(AgentEvent::ToolSuccessful {
        id: "1".into(),
        name: "echo".into(),
        output: "ok".into(),
    });
    app.apply_event(AgentEvent::Token("partial".into()));
    app.apply_event(AgentEvent::ToolCallStart {
        id: "2".into(),
        name: "echo".into(),
    });
    app.apply_event(AgentEvent::RunFailed {
        error: "stream ended before receiving finish_reason".into(),
    });
    app.apply_event(AgentEvent::Done);
    assert!(!app.streaming && !app.finishing);
    assert!(
        matches!(app.messages.last(), Some(ChatMessage::Error { content, .. }) if content.contains("incomplete") && content.contains("Ctrl+R"))
    );
    assert!(matches!(
        app.messages[4],
        ChatMessage::ToolCall {
            state: ToolCallState::Error(_),
            ..
        }
    ));
    assert!(matches!(
        &app.messages[2],
        ChatMessage::ToolCall { state: ToolCallState::Complete(output), .. } if output == "ok"
    ));
    app.apply_event(AgentEvent::Token("retry".into()));
    app.apply_event(AgentEvent::RunCompleted {
        answer: "retry".into(),
    });
    app.apply_event(AgentEvent::Done);
    let answers: Vec<_> = app
        .messages
        .iter()
        .filter_map(|msg| match msg {
            ChatMessage::Assistant {
                status, content, ..
            } => Some((content.as_str(), *status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        answers,
        [
            ("previous", Completed),
            ("before tool", Completed),
            ("partial", Interrupted),
            ("retry", Completed)
        ]
    );
}

#[test]
fn empty_failure_and_cancelled_stream() {
    let mut app = make_app();
    app.messages.clear();
    app.apply_event(AgentEvent::Token(String::new()));
    app.apply_event(AgentEvent::RunFailed {
        error: "response has no choices".into(),
    });
    app.apply_event(AgentEvent::Done);
    assert!(
        matches!(app.messages.as_slice(), [ChatMessage::Error { content, .. }] if content.contains("no answer"))
    );
    app.apply_event(AgentEvent::Token("partial".into()));
    app.apply_event(AgentEvent::Cancelled);
    app.apply_event(AgentEvent::Done);
    assert!(matches!(
        app.messages[1],
        ChatMessage::Assistant {
            status: AssistantStatus::Interrupted,
            ..
        }
    ));
}

#[test]
fn test_run_failed_includes_retry_hint() {
    let mut app = make_app();
    app.apply_event(AgentEvent::RunFailed {
        error: "boom".into(),
    });
    match app.messages.last() {
        Some(ChatMessage::Error { content, .. }) => {
            assert!(content.contains("Ctrl+R"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn test_page_up_increases_scroll_offset() {
    let mut app = make_app();
    app.scroll_offset = 0;
    app.auto_scroll = true;
    let key = KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE);
    app.handle_key(key);
    assert_eq!(app.scroll_offset, 8);
    assert!(!app.auto_scroll);
}

#[test]
fn test_page_down_decreases_scroll_offset() {
    let mut app = make_app();
    app.scroll_offset = 10;
    app.auto_scroll = false;
    let key = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
    app.handle_key(key);
    assert_eq!(app.scroll_offset, 2);
    assert!(!app.auto_scroll);
}

#[test]
fn test_page_down_to_zero_reenables_autoscroll() {
    let mut app = make_app();
    app.scroll_offset = 4;
    app.auto_scroll = false;
    let key = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
    app.handle_key(key);
    assert_eq!(app.scroll_offset, 0);
    assert!(app.auto_scroll);
}

#[test]
fn test_character_insertion() {
    let mut app = make_app();
    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    app.handle_key(key);
    assert_eq!(app.input, "x");
    assert_eq!(app.input_cursor, 1);
}

#[test]
fn test_backspace_deletes() {
    let mut app = make_app();
    app.input = "ab".into();
    app.input_cursor = 1;
    let key = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
    app.handle_key(key);
    assert_eq!(app.input, "b");
    assert_eq!(app.input_cursor, 0);
}

#[test]
fn test_left_right_movement() {
    let mut app = make_app();
    app.input = "abc".into();
    app.input_cursor = 1;

    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.input_cursor, 2);

    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(app.input_cursor, 1);
}

// ── Bang command tests ──────────────────────────────────────

#[test]
fn streaming_bang_command_uses_shell_instead_of_hint() {
    let mut app = make_app();
    app.streaming = true;
    app.input = "!echo hello".into();
    assert!(
        matches!(submit_via_enter(&mut app), Some(RuntimeCommand::RunShell(cmd)) if cmd == "echo hello")
    );
    assert!(app.streaming);
}

#[test]
fn test_bang_command_returns_run_shell() {
    let mut app = make_app();
    app.input = "!echo hello".into();
    app.input_cursor = 11;

    let result = submit_via_enter(&mut app);
    assert!(
        matches!(result, Some(RuntimeCommand::RunShell(ref cmd)) if cmd == "echo hello"),
        "expected RunShell(\"echo hello\"), got {result:?}"
    );
    assert!(!app.streaming);
    assert!(app.input.is_empty());
    assert_eq!(app.input_cursor, 0);
}

#[test]
fn test_apply_shell_output_creates_message() {
    let mut app = make_app();
    app.messages.clear();
    // User !command now uses unified ToolCall with origin: User
    app.apply_event(AgentEvent::ToolCall {
        id: "shell-1".into(),
        name: "shell".into(),
        arguments: "echo test".into(),
        origin: CallOrigin::User,
    });
    app.apply_event(AgentEvent::ToolSuccessful {
        id: "shell-1".into(),
        name: "shell".into(),
        output: "test".into(),
    });
    assert_eq!(app.messages.len(), 1);
    match &app.messages[0] {
        ChatMessage::ToolCall {
            name,
            args,
            state,
            origin,
            ..
        } => {
            assert_eq!(name, "shell");
            assert_eq!(args, "echo test");
            assert!(matches!(origin, CallOrigin::User));
            match state {
                ToolCallState::Complete(output) => assert!(output.contains("test")),
                ToolCallState::Running => panic!("expected Complete"),
                ToolCallState::Error(_) => panic!("expected Complete, got Error"),
                ToolCallState::Rejected(_) => panic!("expected Complete, got Rejected"),
            }
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

#[test]
fn test_bang_empty_command_shows_help() {
    let mut app = make_app();
    app.messages.clear();
    app.input = "!".into();
    app.input_cursor = 1;

    let result = submit_via_enter(&mut app);
    assert!(result.is_none());
    assert_eq!(app.messages.len(), 1);
    match &app.messages[0] {
        ChatMessage::System { content, .. } => {
            assert!(content.contains("Usage"), "got: {content}");
        }
        other => panic!("expected System, got {other:?}"),
    }
}

#[test]
fn test_double_bang_not_treated_as_command() {
    let mut app = make_app();
    app.messages.clear();
    app.input = "!!echo".into();
    app.input_cursor = 6;

    let result = submit_via_enter(&mut app);
    // !! should be treated as a normal message, triggering RunAgent
    assert!(matches!(result, Some(RuntimeCommand::RunAgent(_))));
}

#[test]
fn test_bang_command_whitespace_only() {
    let mut app = make_app();
    app.messages.clear();
    app.input = "!   ".into();
    app.input_cursor = 4;

    let result = submit_via_enter(&mut app);
    assert!(result.is_none());
    // Empty command after trimming should show usage hint
    match &app.messages[0] {
        ChatMessage::System { content, .. } => {
            assert!(content.contains("Usage"), "got: {content}");
        }
        other => panic!("expected System, got {other:?}"),
    }
}

// ── slice_by_display_columns ────────────────────────────────

#[test]
fn test_slice_by_display_columns_ascii() {
    assert_eq!(slice_by_display_columns("hello world", 0, 5), "hello");
    assert_eq!(slice_by_display_columns("hello world", 6, 11), "world");
}

#[test]
fn test_slice_by_display_columns_cjk_aligned() {
    // Each CJK char occupies 2 columns: 你[0,2) 好[2,4) 世[4,6) 界[6,8).
    assert_eq!(slice_by_display_columns("你好世界", 2, 6), "好世");
}

#[test]
fn test_slice_by_display_columns_cjk_partial_overlap_keeps_whole_char() {
    // [1,4) clips 你's right cell and 好's left cell — both chars are
    // still copied in full.
    assert_eq!(slice_by_display_columns("你好世界", 1, 4), "你好");
}

#[test]
fn test_slice_by_display_columns_out_of_bounds() {
    assert_eq!(slice_by_display_columns("abc", 5, 9), "");
    assert_eq!(slice_by_display_columns("abc", 2, 99), "c");
    assert_eq!(slice_by_display_columns("abc", 3, 3), "");
    assert_eq!(slice_by_display_columns("", 0, 4), "");
}

// ── get_selection_text ──────────────────────────────────────

/// Builds an app whose chat area renders `lines`, with the chat block
/// occupying (0,0)-(40,12) so the inner text area starts at (1,1).
fn app_with_chat_lines(lines: &[&str]) -> App {
    let mut app = make_app();
    app.rendered_chat_lines = lines.iter().map(|line| line.to_string()).collect();
    app.total_rendered_lines = lines.len();
    app.visible_chat_height = 10;
    app.chat_area = Rect::new(0, 0, 40, 12);
    app
}

#[test]
fn test_get_selection_text_single_line_column_range() {
    let mut app = app_with_chat_lines(&["10:00:00 > hello world"]);
    // Column 11 is the 'h' in "hello" (8 timestamp + space + "> ").
    app.selection = Some(SelectionState {
        start_line: 0,
        start_col: 11,
        end_line: 0,
        end_col: 16,
        dragging: false,
    });
    assert_eq!(app.get_selection_text(), "hello");
}

#[test]
fn test_get_selection_text_multi_line_truncates_first_and_last() {
    let mut app = app_with_chat_lines(&["first line", "middle line", "last line"]);
    app.selection = Some(SelectionState {
        start_line: 0,
        start_col: 6,
        end_line: 2,
        end_col: 4,
        dragging: false,
    });
    assert_eq!(app.get_selection_text(), "line\nmiddle line\nlast");
}

#[test]
fn test_get_selection_text_upward_drag_same_result() {
    let mut app = app_with_chat_lines(&["first line", "middle line", "last line"]);
    // Dragging from bottom to top must select the same text.
    app.selection = Some(SelectionState {
        start_line: 2,
        start_col: 4,
        end_line: 0,
        end_col: 6,
        dragging: false,
    });
    assert_eq!(app.get_selection_text(), "line\nmiddle line\nlast");
}

#[test]
fn test_get_selection_text_empty_without_finalized_selection() {
    let mut app = app_with_chat_lines(&["some text"]);
    // No selection at all.
    assert_eq!(app.get_selection_text(), "");
    // Still dragging — copy must wait for mouse-up.
    app.selection = Some(SelectionState {
        start_line: 0,
        start_col: 0,
        end_line: 0,
        end_col: 4,
        dragging: true,
    });
    assert_eq!(app.get_selection_text(), "");
}

// ── Mouse-driven selection ──────────────────────────────────

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

/// Builds a mouse event at `(col, row)` with no modifiers held.
fn mouse_event(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn test_mouse_click_without_drag_clears_selection() {
    let mut app = app_with_chat_lines(&["a", "b", "c"]);
    app.handle_mouse_event(&mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 5));
    assert!(app.selection.is_some(), "mouse-down starts a selection");

    app.handle_mouse_event(&mouse_event(MouseEventKind::Up(MouseButton::Left), 5, 5));
    assert!(
        app.selection.is_none(),
        "click without movement must not leave a selection"
    );
}

#[test]
fn test_mouse_drag_records_line_and_column() {
    let mut app = app_with_chat_lines(&["a", "b", "c", "d", "e", "f", "g", "h"]);
    app.handle_mouse_event(&mouse_event(MouseEventKind::Down(MouseButton::Left), 5, 5));
    app.handle_mouse_event(&mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 7));
    app.handle_mouse_event(&mouse_event(MouseEventKind::Up(MouseButton::Left), 10, 7));

    let sel = app.selection.expect("drag leaves a finalized selection");
    assert!(!sel.dragging);
    // Inner area starts at (1,1): down(5,5) → (line 4, col 4),
    // up(10,7) → (line 6, col 9).
    assert_eq!((sel.start_line, sel.start_col), (4, 4));
    assert_eq!((sel.end_line, sel.end_col), (6, 9));
}

// ── Paste placeholders ──────────────────────────────────────

#[test]
fn test_paste_multi_line_becomes_placeholder() {
    let mut app = make_app();
    app.handle_paste("alpha\nbeta\ngamma");
    assert_eq!(app.input, "[Pasted text #1 +3 lines]");
    assert_eq!(app.input_cursor, app.input.len());
    assert_eq!(app.paste_store.len(), 1);
}

#[test]
fn test_paste_single_line_inserts_literally() {
    let mut app = make_app();
    app.handle_paste("just one line");
    assert_eq!(app.input, "just one line");
    assert_eq!(app.paste_store.len(), 0, "single-line paste needs no block");
}

#[test]
fn test_paste_normalizes_crlf() {
    let mut app = make_app();
    app.handle_paste("a\r\nb");
    assert_eq!(app.input, "[Pasted text #1 +2 lines]");
    // The stored content must be '\n'-only.
    let expanded = app.paste_store.expand_prompt(&app.input);
    assert_eq!(expanded, "a\nb");
}

#[test]
fn test_paste_dropped_while_modal_active() {
    let mut app = make_app();
    app.show_help = true;
    app.handle_paste("a\nb");
    assert!(app.input.is_empty());
    assert_eq!(app.paste_store.len(), 0);
}

#[test]
fn test_backspace_deletes_placeholder_atomically() {
    let mut app = make_app();
    app.handle_paste("a\nb");
    let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
    app.handle_key(backspace);
    assert_eq!(app.input, "");
    assert_eq!(app.input_cursor, 0);
    assert_eq!(
        app.paste_store.len(),
        0,
        "block removed with its placeholder"
    );
}

#[test]
fn test_backspace_after_placeholder_deletes_one_char() {
    let mut app = make_app();
    app.handle_paste("a\nb");
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    // Only the typed 'x' is gone; the placeholder survives.
    assert_eq!(app.input, "[Pasted text #1 +2 lines]");
    assert_eq!(app.paste_store.len(), 1);
}

#[test]
fn test_enter_expands_placeholders_into_one_message() {
    let mut app = make_app();
    app.messages.clear();
    app.input = "review: ".to_string();
    app.input_cursor = app.input.len();
    app.handle_paste("line one\nline two");

    let result = submit_via_enter(&mut app);
    match result {
        Some(RuntimeCommand::RunAgent(content)) => {
            assert_eq!(content, "review: line one\nline two");
        }
        other => panic!("expected RunAgent, got {other:?}"),
    }
    assert_eq!(app.paste_store.len(), 0, "store cleared on submit");
    // History stores the expanded form so Up-recall never needs blocks.
    assert_eq!(
        app.history.last().map(|entry| entry.as_str()),
        Some("review: line one\nline two")
    );
}

#[test]
fn test_enter_expands_placeholders_while_streaming() {
    let mut app = make_app();
    app.streaming = true;
    app.handle_paste("hint line 1\nhint line 2");

    let result = submit_via_enter(&mut app);
    assert!(result.is_none(), "streaming inject returns no command");
    let pending = app.runtime.ui().pending_hints;
    let pending = pending.snapshot().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].content, "hint line 1\nhint line 2");
}

#[test]
fn test_hand_typed_placeholder_passes_through_untouched() {
    let mut app = make_app();
    app.messages.clear();
    // No paste block is registered — the literal text is the message.
    app.input = "what does [Pasted text #1 +2 lines] mean?".to_string();
    app.input_cursor = app.input.len();

    let result = submit_via_enter(&mut app);
    match result {
        Some(RuntimeCommand::RunAgent(content)) => {
            assert_eq!(content, "what does [Pasted text #1 +2 lines] mean?");
        }
        other => panic!("expected RunAgent, got {other:?}"),
    }
}

#[test]
fn test_unbound_ctrl_letter_does_not_insert_character() {
    let mut app = make_app();
    // Ctrl+Z is not a bound shortcut — it must not insert a literal 'z'
    // (crossterm reports Ctrl+letters as Char(c) + CONTROL).
    app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(app.input, "");

    // A plain 'z' (no CONTROL) still inserts normally.
    app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
    assert_eq!(app.input, "z");
}

/// Moving within the draft takes precedence over recalling a previous prompt.
#[test]
fn history_round_trip_restores_multiline_draft() {
    let mut app = make_app();
    app.history.push("previous".into());
    app.input = "中文\na".into();
    app.input_cursor = app.input.len();
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    app.handle_key(up);
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(app.input, "x中文\na");
    app.handle_key(up);
    assert_eq!(app.input, "previous");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.input, "x中文\na");
    assert_eq!(app.input_cursor, app.input.len());
}

/// Expanded multiline blocks can contain command syntax without triggering it.
#[test]
fn pasted_command_prefixes_remain_prompt_text() {
    for text in ["!echo hello\nsecond line", "/exit\nsecond line"] {
        let mut app = make_app();
        app.handle_paste(text);
        assert!(
            matches!(submit_via_enter(&mut app), Some(RuntimeCommand::RunAgent(prompt)) if prompt == text)
        );
        assert!(!app.should_quit);
        assert!(app.pending_shell_confirm.is_none());
    }
}

/// Simulates Enter: calls handle_key with Enter, returns the command.
fn submit_via_enter(app: &mut App) -> Option<RuntimeCommand> {
    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.handle_key(key)
}

/// A staged URL must stay local until the next Enter and survive explicit retry.
#[test]
fn image_command_stages_then_submits_ordered_content_and_retries()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = make_app();
    app.input = "/image https://example.org/chart?token=private".into();
    app.input_cursor = app.input.len();
    assert!(submit_via_enter(&mut app).is_none());
    assert_eq!(app.input, "[Image #1]");
    assert!(!app.streaming);
    app.handle_paste("compare");
    app.handle_paste("\n/image https://example.org/second");
    // Multi-line text paste is opaque. It cannot trigger another local command.
    let Some(RuntimeCommand::RunAgent(prompt)) = submit_via_enter(&mut app) else {
        return Err("missing image prompt".into());
    };
    assert_eq!(
        prompt.text_preview(),
        "[Image]compare\n/image https://example.org/second"
    );
    assert!(!format!("{prompt:?}").contains("private"));
    assert!(app.history.is_empty());
    app.streaming = false;
    let retry = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert!(matches!(retry,Some(RuntimeCommand::RunAgent(input)) if input==prompt));
    Ok(())
}

/// Images queued during a run follow the same tool-safe boundary as text hints.
#[test]
fn streaming_images_keep_their_order_and_backspace_removes_a_whole_image()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = make_app();
    app.streaming = true;
    app.input = "/image https://example.org/one".into();
    assert!(submit_via_enter(&mut app).is_none());
    app.input.push_str("\n/image https://example.org/two");
    assert!(submit_via_enter(&mut app).is_none());
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.paste_store.len(), 1);
    app.handle_paste("details");
    assert!(submit_via_enter(&mut app).is_none());
    let hints = app.runtime.ui().pending_hints.snapshot()?;
    assert_eq!(hints[0].content.text_preview(), "[Image]\ndetails");
    Ok(())
}
