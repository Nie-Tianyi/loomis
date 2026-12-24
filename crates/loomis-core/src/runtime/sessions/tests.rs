//! Exercise session ownership and restoration through the runtime façade.
use super::*;
use agent_oxide::provider::Role;

/// Bound command waits so an unreleased lease fails the test.
pub(super) async fn receive(runtime: &Runtime) -> SessionNotice {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(notice) = runtime.session_notice() {
                return notice;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("session command timed out")
}

/// Extract the confirmed UUID before sending another command.
pub(super) async fn opened(runtime: &Runtime) -> String {
    match receive(runtime).await {
        SessionNotice::Opened(id) => id,
        other => panic!("{other:?}"),
    }
}

/// A recoverable local definition emits one display notice after opening.
/// The session writer must never receive the diagnostic text.
#[tokio::test]
async fn discovery_warning_is_displayed_once_and_never_saved()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let directory = root.path().join(".loomis/subagents");
    std::fs::create_dir_all(&directory)?;
    std::fs::write(
        directory.join("review.md"),
        "---\nname: review\ndescription: Review diff: check tests\ntools: [read]\n---\nReview.",
    )?;
    let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
    let _events = runtime.spawn();
    let first = opened(&runtime).await;
    let SessionNotice::StartupDiagnostic(message) = receive(&runtime).await else {
        return Err("expected a discovery warning".into());
    };
    assert!(message.contains("review.md:3:"));
    assert!(
        runtime
            .ui()
            .subagent_names
            .iter()
            .any(|name| name == "review")
    );
    runtime.send(RuntimeCommand::ClearConversation);
    assert_ne!(opened(&runtime).await, first);
    runtime.send(RuntimeCommand::SaveSession(None));
    assert!(matches!(receive(&runtime).await, SessionNotice::Saved(_)));
    runtime.shutdown_and_wait().await?;
    let transcript = root
        .path()
        .join(".loomis/threads")
        .join(format!("{first}.jsonl"));
    assert!(!std::fs::read_to_string(transcript)?.contains("Loaded after quoting"));
    Ok(())
}

/// Application-specific metadata can be invalid even in a structurally
/// valid session. The current writer must survive that failed handoff.
#[tokio::test]
async fn malformed_saved_tasks_leave_active_session_writable()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
    let _events = runtime.spawn();
    let first = opened(&runtime).await;
    let invalid = Session::create_with_messages(
        runtime.inner.sessions.store.clone(),
        vec![agent_oxide::Message::new(Role::System, "[TODO] malformed")],
    )
    .await?;
    let next = invalid.id();
    invalid.close().await?;
    runtime.send(RuntimeCommand::OpenSession(next.as_str().into()));
    assert!(matches!(receive(&runtime).await, SessionNotice::Error(_)));
    runtime.send(RuntimeCommand::SaveSession(None));
    assert!(matches!(receive(&runtime).await,SessionNotice::Saved(id) if id==first));
    runtime.shutdown_and_wait().await?;
    Ok(())
}

/// Queue both edits before yielding so the active run must drain first.
/// The invalid skill must report its error before the valid edit and switch.
#[tokio::test]
async fn deferred_edits_finish_in_order_before_handoff() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
    let _events = runtime.spawn();
    let original = opened(&runtime).await;
    let ui = runtime.ui();
    let skill = ui
        .skill_registry
        .list()
        .first()
        .ok_or("missing fixture skill")?
        .name
        .clone();
    runtime.run_agent("cancel before model I/O".into());
    runtime.send(RuntimeCommand::LoadSkill("invalid name".into()));
    runtime.send(RuntimeCommand::LoadSkill(skill.clone()));
    runtime.clear_conversation();

    assert!(
        matches!(receive(&runtime).await, SessionNotice::Error(reason) if reason.contains("Unknown skill"))
    );
    assert!(matches!(receive(&runtime).await, SessionNotice::SkillLoaded(name) if name == skill));
    assert_ne!(opened(&runtime).await, original);
    assert!(
        ui.active_skills
            .read()
            .map_err(|_| "skill lock poisoned")?
            .is_empty()
    );

    runtime.send(RuntimeCommand::OpenSession(original.clone()));
    assert_eq!(opened(&runtime).await, original);
    assert!(
        ui.active_skills
            .read()
            .map_err(|_| "skill lock poisoned")?
            .contains_key(&skill)
    );
    runtime.shutdown_and_wait().await?;
    Ok(())
}

/// Queue both commands before yielding on a single-thread runtime. The first
/// record requires the driver to yield, so stop is set before any model I/O.
#[tokio::test]
async fn switching_drains_the_cancelled_run_into_its_original_session() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::build(CoreConfig::new("unused", root.path()))
        .await
        .unwrap();
    let mut events = runtime.spawn();
    let first = opened(&runtime).await;
    let ui = runtime.ui();
    runtime.inject_hint("old hint".into());
    runtime.run_agent("old input".into());
    runtime.clear_conversation();
    assert_ne!(opened(&runtime).await, first);
    assert!(ui.pending_hints.snapshot().unwrap().is_empty());
    assert!(
        !ui.memory
            .read()
            .unwrap()
            .messages()
            .iter()
            .any(|msg| msg.content == "old input")
    );
    let mut terminal = Vec::new();
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            AgentEvent::Cancelled
                | AgentEvent::Done
                | AgentEvent::RunFailed { .. }
                | AgentEvent::RunCompleted { .. }
        ) {
            terminal.push(event);
        }
    }
    assert!(matches!(
        terminal.as_slice(),
        [AgentEvent::Cancelled, AgentEvent::Done]
    ));
    runtime.send(RuntimeCommand::OpenSession(first.clone()));
    assert_eq!(opened(&runtime).await, first);
    assert_eq!(
        ui.memory.read().unwrap().messages().last().unwrap().content,
        "old input"
    );
    runtime.shutdown_and_wait().await.unwrap();
}

/// An action queued before a switch must stay in the source session.
/// No network calls are needed for local skills and direct shell commands.
#[tokio::test]
async fn switch_restores_skills_but_discards_unsent_shell_output() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::build(CoreConfig::new("unused", root.path()))
        .await
        .unwrap();
    let _events = runtime.spawn();
    let first = opened(&runtime).await;
    let ui = runtime.ui();
    let skill = ui.skill_registry.list().first().unwrap().name.clone();
    for _ in 0..2 {
        runtime.send(RuntimeCommand::LoadSkill(skill.clone()));
        assert!(matches!(
            receive(&runtime).await,
            SessionNotice::SkillLoaded(_)
        ));
    }
    let hints = ui.pending_hints.clone();
    let old = ui.memory.read().unwrap();
    runtime.run_shell("echo recorded-output".into());
    runtime.clear_conversation();
    assert_ne!(opened(&runtime).await, first);
    assert!(ui.run_metrics.snapshot().run_id.is_none());
    assert!(hints.push(old.context_id(), "stale").is_err());
    assert!(ui.active_skills.read().unwrap().is_empty());
    assert!(
        !ui.memory
            .read()
            .unwrap()
            .messages()
            .iter()
            .any(|m| m.role == Role::Tool)
    );
    runtime.send(RuntimeCommand::OpenSession(first.clone()));
    assert_eq!(opened(&runtime).await, first);
    let restored = ui.memory.read().unwrap();
    assert_eq!(
        restored
            .messages()
            .iter()
            .filter(|m| m
                .content
                .as_text()
                .unwrap_or_default()
                .starts_with(agent_oxide::skills::SKILL_MARKER))
            .count(),
        1
    );
    assert!(
        !restored
            .messages()
            .iter()
            .any(|m| m.content.text_preview().contains("recorded-output"))
    );
    assert!(ui.active_skills.read().unwrap().contains_key(&skill));
    runtime.send(RuntimeCommand::ClearContext);
    assert_eq!(opened(&runtime).await, first);
    assert!(ui.memory.read().unwrap().is_empty());
    runtime.shutdown_and_wait().await.unwrap();
    let store = JsonlStore::new(root.path().join(".loomis/threads"));
    let history = agent_oxide::persistence::load_trajectory(&store, first.parse().unwrap())
        .await
        .unwrap();
    assert!(history.restore_memory().unwrap().is_empty());
    let shell = crate::RunSnapshot::from_events(history.events().map(|(_, event)| event));
    assert_eq!((shell.tool_calls, shell.attempts), (0, 0));
}

/// Use a private workspace to verify both shutdown and a fresh driver.
#[tokio::test]
async fn save_switch_and_restart_by_uuid_without_snapshot_files() {
    let root = tempfile::tempdir().unwrap();
    let config = || CoreConfig::new("unused", root.path());
    let runtime = Runtime::build(config()).await.unwrap();
    let _events = runtime.spawn();
    let first = opened(&runtime).await;
    for title in [Some("first".into()), None] {
        runtime.send(RuntimeCommand::SaveSession(title));
        assert!(matches!(receive(&runtime).await, SessionNotice::Saved(id) if id == first));
    }
    runtime.send(RuntimeCommand::ClearConversation);
    let second = opened(&runtime).await;
    assert_ne!(first, second);
    runtime.send(RuntimeCommand::ListSessions);
    assert!(
        matches!(receive(&runtime).await, SessionNotice::Listed(rows)
        if rows.len() == 2 && rows.contains(&(first.clone(), Some("first".into()))))
    );
    runtime.send(RuntimeCommand::OpenSession(first.clone()));
    assert_eq!(opened(&runtime).await, first);
    runtime.shutdown_and_wait().await.unwrap();
    let directory = root.path().join(".loomis/threads");
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
    assert!(!root.path().join(".loomis/current").exists());
    let restarted = Runtime::build(config()).await.unwrap();
    let _events = restarted.spawn();
    let _ = opened(&restarted).await;
    restarted.send(RuntimeCommand::OpenSession(first.clone()));
    assert_eq!(opened(&restarted).await, first);
    restarted.shutdown_and_wait().await.unwrap();
    Session::open(Arc::new(JsonlStore::new(directory)), first.parse().unwrap())
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
}
