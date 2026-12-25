//! Exercise the lifecycle with temporary profiles and an offline synthesis client.
use agent_oxide::memory::Memory;
use agent_oxide::provider::LLMClient;
use agent_oxide::provider::{CompletionRequest, Message, Role};

use super::*;

// ── Helpers ──────────────────────────────────────────────────

/// Build a minimal `ProfileHook` for testing lifecycle callbacks.
///
/// Uses a temp directory so profile.json is never written to the
/// real project during tests.
fn make_hook(tmp: &tempfile::TempDir) -> ProfileHook {
    ProfileHook::new(tmp.path().to_path_buf(), "deepseek-chat".to_string())
}

fn make_memory() -> SharedMemory {
    SharedMemory::default()
}

/// A dummy ToolCall for tests that only need the name.
fn dummy_tool_call(name: &str) -> ToolCall {
    ToolCall {
        index: 0,
        id: format!("call_{name}"),
        kind: agent_oxide::provider::ToolCallKind::Function,
        function: agent_oxide::provider::ToolCallFunction {
            name: name.to_string(),
            arguments: "{}".to_string(),
        },
    }
}

// ── [PROFILE] injection ──────────────────────────────────────

#[tokio::test]
async fn test_injects_profile_message() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let mut memory = Memory::new();

    crate::hooks::edit(&hook, &mut memory).await;

    let mem = &memory;
    let profile_msg = mem.messages().iter().find(|m| {
        m.role == Role::System
            && m.content
                .as_text()
                .unwrap_or_default()
                .starts_with(PROFILE_MARKER)
    });

    assert!(
        profile_msg.is_some(),
        "expected [PROFILE] System message after before_llm_call"
    );
    let content = &profile_msg.unwrap().content.text_preview();
    assert!(
        content.contains("Sessions:"),
        "should contain session count"
    );
    assert!(content.contains("Language:"), "should contain language");
}

#[tokio::test]
async fn test_removes_old_profile_message_on_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let mut memory = Memory::new();

    // Pre-seed with a stale [PROFILE] message.
    {
        let mem = &mut memory;
        mem.push(Message::new(
            Role::System,
            "[PROFILE]\n- Sessions: 1\n- Language: en-US",
        ));
    }

    // Run the hook — should replace, not duplicate.
    crate::hooks::edit(&hook, &mut memory).await;

    let mem = &memory;
    let count = mem
        .messages()
        .iter()
        .filter(|m| {
            m.role == Role::System
                && m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(PROFILE_MARKER)
        })
        .count();
    assert_eq!(
        count, 1,
        "[PROFILE] message should be unique (not duplicated)"
    );
}

#[tokio::test]
async fn test_preserves_non_profile_system_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let mut memory = Memory::new();

    // Pre-seed with a regular System message.
    {
        let mem = &mut memory;
        mem.push(Message::new(Role::System, "Regular system prompt"));
    }

    crate::hooks::edit(&hook, &mut memory).await;

    let mem = &memory;
    assert!(
        mem.messages()
            .iter()
            .any(|m| m.role == Role::System && m.content == "Regular system prompt"),
        "non-profile System messages should survive"
    );
}

// ── Tool tracking ────────────────────────────────────────────

#[test]
fn test_tracks_tool_call_stats() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let _memory = make_memory();

    let tc = dummy_tool_call("read");

    // Simulate: call -> success, call -> failure, call -> success.
    hook.on_tool_finish("test", &tc, ToolOutcome::Success("output"));
    // total=1, success=1, fail=0

    hook.on_tool_finish("test", &tc, ToolOutcome::Failed("permission denied"));
    // total=2, success=1, fail=1

    hook.on_tool_finish("test", &tc, ToolOutcome::Success("output"));
    // total=3, success=2, fail=1

    let store = hook.store.read().unwrap();
    let stats = store.profile.tool_stats.get("read").unwrap();
    assert_eq!(stats.total_calls, 3);
    assert_eq!(stats.successes, 2);
    assert_eq!(stats.failures, 1);
}

#[test]
fn test_tracks_multiple_tools_independently() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let _memory = make_memory();

    let read_tc = dummy_tool_call("read");
    let edit_tc = dummy_tool_call("edit");

    hook.on_tool_finish("test", &read_tc, ToolOutcome::Success(""));

    hook.on_tool_finish("test", &edit_tc, ToolOutcome::Success(""));

    hook.on_tool_finish("test", &edit_tc, ToolOutcome::Failed(""));

    let store = hook.store.read().unwrap();
    assert_eq!(store.profile.tool_stats.get("read").unwrap().total_calls, 1);
    assert_eq!(store.profile.tool_stats.get("edit").unwrap().total_calls, 2);
}

#[test]
fn aborted_and_rejected_requests_have_separate_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);

    let tc = dummy_tool_call("shell");
    hook.on_tool_finish("test", &tc, ToolOutcome::Rejected("policy"));
    hook.on_tool_finish("test", &tc, ToolOutcome::Aborted("cancelled"));

    let store = hook.store.read().unwrap();
    let stats = store.profile.tool_stats.get("shell").unwrap();
    assert_eq!(stats.total_calls, 2);
    assert_eq!(stats.aborted, 1);
    assert_eq!(stats.successes, 0);
    assert_eq!(stats.failures, 0);
    assert_eq!(stats.rejected(), 1);
}

// ── Language detection ───────────────────────────────────────

#[tokio::test]
async fn test_language_detection_chinese() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let memory = make_memory();

    hook.on_run_start(
        "test",
        "帮我写一个函数",
        &memory,
        &mut agent_oxide::HookContext::default(),
    )
    .await;

    let store = hook.store.read().unwrap();
    assert_eq!(store.profile.language_preference, "zh-CN");
}

#[tokio::test]
async fn test_language_sticks_after_detection() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let memory = make_memory();

    // First message: Chinese.
    hook.on_run_start(
        "s1",
        "你好",
        &memory,
        &mut agent_oxide::HookContext::default(),
    )
    .await;
    // Second message: English.
    hook.on_run_start(
        "s2",
        "hello world",
        &memory,
        &mut agent_oxide::HookContext::default(),
    )
    .await;

    let store = hook.store.read().unwrap();
    assert_eq!(
        store.profile.language_preference, "zh-CN",
        "should remain zh-CN after English-only message"
    );
}

#[tokio::test]
async fn test_language_stays_en_for_ascii() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let memory = make_memory();

    hook.on_run_start(
        "test",
        "write a function",
        &memory,
        &mut agent_oxide::HookContext::default(),
    )
    .await;

    let store = hook.store.read().unwrap();
    assert_eq!(store.profile.language_preference, "en-US");
}

struct SynthesisClient(std::sync::atomic::AtomicUsize);

impl LLMClient for SynthesisClient {
    async fn generate(
        &self,
        request: CompletionRequest,
    ) -> Result<agent_oxide::provider::CompletionResponse, agent_oxide::provider::ProviderError>
    {
        tokio::task::yield_now().await;
        assert_eq!(request.model, "mock");
        let attempt = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if attempt == 0 {
            return Err(agent_oxide::provider::ProviderError::Parse("retry".into()));
        }
        Ok(serde_json::from_value(serde_json::json!({
            "id": "mock", "object":"chat.completion", "created":0, "model":"mock",
            "choices":[{"index":0, "finish_reason":if attempt == 1 { "length" } else { "stop" }, "message":{
                "role":"assistant", "content":r#"{"preferences":["brief"]}"#
            }}]
        }))
        .unwrap())
    }

    async fn stream(
        &self,
        _: CompletionRequest,
    ) -> Result<
        futures_util::stream::BoxStream<
            'static,
            Result<agent_oxide::provider::StreamChunk, agent_oxide::provider::ProviderError>,
        >,
        agent_oxide::provider::ProviderError,
    > {
        unreachable!()
    }
}

#[tokio::test]
async fn synthesis_retries_after_failure_and_drops_cancelled_work() {
    use std::sync::atomic::Ordering;
    let tmp = tempfile::tempdir().unwrap();
    let hook = ProfileHook::new(tmp.path().to_owned(), "mock".into());
    let client = SynthesisClient(Default::default());
    let memory = SharedMemory::from(Memory::from(vec![Message::new(Role::User, "hello")]));
    let outcome = RunOutcome::Success {
        answer: "done".into(),
    };
    for _ in 0..4 {
        hook.on_run_finish(
            "s",
            &outcome,
            &memory,
            &mut agent_oxide::HookContext::new(&client),
        )
        .await;
    }
    assert_eq!(client.0.load(Ordering::SeqCst), 0);
    hook.on_run_finish(
        "s",
        &outcome,
        &memory,
        &mut agent_oxide::HookContext::new(&client),
    )
    .await;
    assert_eq!(client.0.load(Ordering::SeqCst), 1);
    assert_eq!(hook.store.read().unwrap().profile.last_synthesis_session, 0);
    {
        let mut context = agent_oxide::HookContext::new(&client);
        let mut pending = std::pin::pin!(hook.on_run_finish("s", &outcome, &memory, &mut context));
        assert!(futures_util::poll!(&mut pending).is_pending());
        assert!(memory.read().is_ok());
        assert!(hook.store.try_write().is_ok());
    }
    assert_eq!(hook.store.read().unwrap().profile.last_synthesis_session, 0);
    hook.on_run_finish(
        "s",
        &outcome,
        &memory,
        &mut agent_oxide::HookContext::new(&client),
    )
    .await;
    // A truncated response can still contain a complete JSON object.
    {
        let store = hook.store.read().unwrap();
        assert_eq!(store.profile.last_synthesis_session, 0);
        assert!(store.profile.preferences.is_empty());
    }
    hook.on_run_finish(
        "s",
        &outcome,
        &memory,
        &mut agent_oxide::HookContext::new(&client),
    )
    .await;
    let store = hook.store.read().unwrap();
    assert_eq!(store.profile.last_synthesis_session, 8);
    assert_eq!(store.profile.preferences, ["brief"]);
}

/// Simulate out-of-order responses without relying on task scheduling.
/// The later run's evidence must survive both in memory and on disk.
#[test]
fn delayed_synthesis_preserves_newer_preferences() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let hook = make_hook(&root);
    for _ in 1..SYNTHESIS_INTERVAL {
        assert!(hook.finish_run().is_none());
    }

    // Both runs are due because neither has committed a checkpoint yet.
    let earlier = hook.finish_run().ok_or("missing first snapshot")?;
    let later = hook.finish_run().ok_or("missing retry snapshot")?;
    hook.commit_synthesis(
        later.total_sessions,
        serde_json::from_str(r#"{"preferences":["new"]}"#)?,
    );
    hook.commit_synthesis(
        earlier.total_sessions,
        serde_json::from_str(r#"{"preferences":["old"]}"#)?,
    );

    let saved = ProfileStore::load(root.path());
    let live = hook.store.read().map_err(|_| "profile lock poisoned")?;
    for profile in [&live.profile, &saved.profile] {
        assert_eq!(profile.preferences, ["new"]);
        assert_eq!(profile.last_synthesis_session, later.total_sessions);
        assert_eq!(profile.total_sessions, later.total_sessions);
    }
    Ok(())
}

// ── Session counter ──────────────────────────────────────────

#[tokio::test]
async fn test_total_sessions_incremented() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = make_hook(&tmp);
    let memory = make_memory();

    // Run fewer than SYNTHESIS_INTERVAL iterations so the
    // test stays in the rule-engine code path (no LLM call).
    // The increment logic is independent of synthesis triggering.
    for _ in 0..4 {
        hook.on_run_finish(
            "test",
            &RunOutcome::Cancelled,
            &memory,
            &mut agent_oxide::HookContext::default(),
        )
        .await;
    }

    let store = hook.store.read().unwrap();
    assert_eq!(store.profile.total_sessions, 4);
}

/// A manually advanced checkpoint must not underflow the synthesis interval.
#[tokio::test]
async fn future_checkpoint_defers_synthesis() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let hook = make_hook(&root);
    hook.store
        .write()
        .map_err(|_| "profile lock poisoned")?
        .profile
        .last_synthesis_session = 10;
    hook.on_run_finish(
        "s",
        &RunOutcome::Success {
            answer: String::new(),
        },
        &make_memory(),
        &mut agent_oxide::HookContext::default(),
    )
    .await;
    let store = hook.store.read().map_err(|_| "profile lock poisoned")?;
    assert_eq!(store.profile.total_sessions, 1);
    assert_eq!(store.profile.last_synthesis_session, 10);
    Ok(())
}
