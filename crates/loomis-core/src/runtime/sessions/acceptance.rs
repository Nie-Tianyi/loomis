//! Drive the production runtime over loopback HTTP, including a new process
//! for the resumed turn. No provider key, network service or global env mutation.
use super::*;
use agent_oxide::{
    events::{EventKind, ToolStatus},
    persistence::{Trajectory, load_trajectory},
    provider::Role,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

/// Verify actual JSON and cold replay without sending data to a remote provider.
#[tokio::test]
async fn resumed_image_turn_keeps_flash_and_the_original_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::{ContentBlock, Image, MessageContent};
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut previous = None;
    let initial = MessageContent::blocks(vec![
        ContentBlock::text("inspect"),
        ContentBlock::image(Image::from_bytes(b"GIF89a")?),
    ])?;
    for input in [initial, MessageContent::from("details?")] {
        let mut config = CoreConfig::new("fixture", root.path())
            .auto_title(false)
            .model("text-only");
        config.test_endpoint = Some(format!("http://{}", listener.local_addr()?));
        if let Some(id) = previous.take() {
            config = config.resume(id);
        }
        let runtime = Runtime::build(config).await?;
        let mut events = runtime.spawn();
        previous = Some(super::tests::opened(&runtime).await);
        runtime.run_agent(input);
        let reply = response(json!({"content":"done"}), "stop", false);
        let (completed, request) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(done(&mut events), exchange(&listener, "200 OK", reply))
        })
        .await?;
        completed?;
        let request = request?;
        assert_eq!(request["model"], "deepseek-flash");
        let first = request["messages"]
            .as_array()
            .and_then(|messages| messages.iter().find(|m| m["role"] == "user"))
            .ok_or("missing user")?;
        assert_eq!(
            first["content"],
            json!([{"type":"text","text":"inspect"},{"type":"image_url","image_url":{"url":"data:image/gif;base64,R0lGODlh"}}])
        );
        runtime.shutdown_and_wait().await?;
    }
    Ok(())
}

/// A bounded local HTTP exchange. Closing each connection avoids keepalive state.
async fn exchange(
    listener: &TcpListener,
    status: &str,
    body: String,
) -> Result<Value, std::io::Error> {
    let (mut socket, request) = read_request(listener).await?;
    respond(&mut socket, status, body).await?;
    Ok(request)
}

/// Split receipt and reply so concurrent calls can finish in either order.
async fn read_request(listener: &TcpListener) -> std::io::Result<(tokio::net::TcpStream, Value)> {
    let (mut socket, _) = listener.accept().await?;
    let mut reader = BufReader::new(&mut socket);
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut request = vec![0; length.ok_or(std::io::ErrorKind::InvalidData)?];
    reader.read_exact(&mut request).await?;
    Ok((socket, serde_json::from_slice(&request)?))
}

/// Return a single response using the wire format selected by the fixture.
async fn respond(
    socket: &mut tokio::net::TcpStream,
    status: &str,
    body: String,
) -> std::io::Result<()> {
    let mime = if body.starts_with("data:") {
        "text/event-stream"
    } else {
        "application/json"
    };
    let frame = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {mime}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(frame.as_bytes()).await?;
    Ok(())
}

/// Exceed the production retention window. The first group includes a policy
/// rejection and a failed read. All paths are in the temporary workspace.
fn tools(round: usize) -> Value {
    let calls = (0..if round == 1 { 18 } else { 16 })
        .map(|index| {
            let (name, arguments) = match index {
                16 => ("read", json!({"file_path":"missing.txt"})),
                17 => ("shell", json!({"command":"echo denied"})),
                _ => ("read", json!({"file_path":"fixture.txt"})),
            };
            json!({"id":format!("call-{round}-{index}"),"type":"function","index":index,
            "function":{"name":name,"arguments":arguments.to_string()}})
        })
        .collect::<Vec<_>>();
    json!({"tool_calls":calls})
}

/// Return either an SSE model response or a non-streaming summary.
fn response(delta: Value, reason: &str, summary: bool) -> String {
    let tokens = if reason == "tool_calls" { 1_000_001 } else { 5 };
    let mut reply = json!({"id":"fixture","object":"chat.completion","created":1,"model":"test",
        "choices":[{"index":0,"finish_reason":reason}],
        "usage":{"prompt_tokens":tokens,"completion_tokens":1,"total_tokens":tokens+1}});
    if summary {
        reply["choices"][0]["message"] = delta;
        reply.to_string()
    } else {
        reply["choices"][0]["delta"] = delta;
        format!("data: {reply}\n\ndata: [DONE]\n\n")
    }
}

/// Verify a complete terminal pair for the current run.
async fn done(events: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Result<(), String> {
    let mut completed = false;
    while let Some(event) = events.recv().await {
        match event {
            AgentEvent::RunCompleted { .. } if !completed => completed = true,
            AgentEvent::Done if completed => return Ok(()),
            AgentEvent::RunFailed { error } => return Err(error),
            AgentEvent::RunCompleted { .. } | AgentEvent::Cancelled | AgentEvent::Done => {
                return Err("unexpected terminal".into());
            }
            _ => {}
        }
    }
    Err("missing Done".into())
}

/// Execute one turn and compare all serialized requests with their replay prefixes.
async fn turn(root: &Path, existing: Option<String>) -> Result<String, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = CoreConfig::new("fixture", root).auto_title(false);
    config.test_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let resumed = existing.is_some();
    if let Some(id) = &existing {
        config = config.resume(id);
    }
    let runtime = Runtime::build(config).await?;
    let mut events = runtime.spawn();
    let id = super::tests::opened(&runtime).await;
    let ui = runtime.ui();
    if let Some(previous) = existing {
        assert_eq!(id, previous);
        let history = load_trajectory(runtime.inner.sessions.store.as_ref(), id.parse()?).await?;
        assert_eq!(
            ui.memory.read()?.messages(),
            history.restore_memory()?.messages()
        );
        assert!(ui.plan_mode.active.load(Ordering::SeqCst));
    } else {
        runtime.set_plan_mode(true);
    }
    let model = async {
        let mut requests = Vec::new();
        if !resumed {
            requests.push(exchange(&listener, "503 Unavailable", "{}".into()).await?);
            for round in 1..=2 {
                requests.push(
                    exchange(
                        &listener,
                        "200 OK",
                        response(tools(round), "tool_calls", false),
                    )
                    .await?,
                );
                let summary = response(
                    json!({"role":"assistant","content":format!("summary-{round}")}),
                    "stop",
                    true,
                );
                let request = exchange(&listener, "200 OK", summary).await?;
                assert_eq!(request["stream"], false);
                assert_eq!(request["model"], crate::config::DEFAULT_FLASH_MODEL);
                assert!(
                    request["messages"][0]["content"].as_str().is_some_and(
                        |prompt| prompt.starts_with(crate::hooks::SUMMARY_INSTRUCTIONS)
                    )
                );
                if round == 1 {
                    requests.push(
                        exchange(
                            &listener,
                            "200 OK",
                            response(json!({"content":"partial"}), "length", false),
                        )
                        .await?,
                    );
                }
            }
        }
        requests.push(
            exchange(
                &listener,
                "200 OK",
                response(json!({"content":"done"}), "stop", false),
            )
            .await?,
        );
        Ok::<_, std::io::Error>(requests)
    };
    runtime.run_agent(if resumed { "continue" } else { "start" }.into());
    let (completed, requests) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(done(&mut events), model)
    })
    .await?;
    completed?;
    let requests = requests?;
    assert!(
        requests
            .iter()
            .all(|request| request["model"] == crate::config::DEFAULT_MODEL)
    );
    let live = ui.run_metrics.snapshot();
    let run = live.run_id.ok_or("missing run ID")?;
    runtime.shutdown_and_wait().await?;
    assert!(events.try_recv().is_err());
    let directory = root.join(".loomis/threads");
    assert_eq!(std::fs::read_dir(&directory)?.count(), 1);
    let history = load_trajectory(&JsonlStore::new(directory), id.parse()?).await?;
    assert_eq!(
        crate::RunSnapshot::from_events(history.run(run).map(|(_, event)| event)),
        live
    );
    let mut dispatch = 0;
    let mut edits = Vec::new();
    let mut originals = 0;
    for (seq, event) in history.run(run) {
        match &event.kind {
            EventKind::LlmRequested {
                context_version, ..
            } => {
                let batches: Vec<_> = history
                    .batches
                    .iter()
                    .filter(|batch| batch.receipt().last.0.get() <= seq)
                    .cloned()
                    .collect();
                let through = batches.last().ok_or("empty prefix")?.receipt().last;
                let context = Trajectory { through, batches }.restore_memory()?;
                assert_eq!(context.version(), *context_version);
                assert_eq!(
                    serde_json::to_value(context.messages())?,
                    requests[dispatch]["messages"]
                );
                dispatch += 1;
            }
            EventKind::ToolResult {
                message,
                status: ToolStatus::Succeeded,
                ..
            } => {
                assert!(
                    message
                        .body
                        .content
                        .text_preview()
                        .contains("original-body")
                );
                originals += 1;
            }
            EventKind::ContextEdited(patch) if patch.origin().ends_with("_compact") => {
                edits.push(patch.origin())
            }
            _ => {}
        }
    }
    assert_eq!(dispatch, requests.len());
    if resumed {
        assert_eq!((live.steps, live.retries, live.tool_calls), (1, 0, 0));
        assert!(requests[0]["messages"].to_string().contains("summary-2"));
    } else {
        assert_eq!(edits, ["micro_compact", "macro_compact"].repeat(2));
        assert_eq!(
            (originals, live.tool_errors, live.tool_rejections),
            (32, 1, 1)
        );
        assert_eq!(
            (
                live.steps,
                live.retries,
                live.length_stops,
                live.auxiliary_calls
            ),
            (4, 1, 1, 2)
        );
    }
    Ok(id)
}

/// Reopen the only log from a clean test process with no shared heap state.
#[tokio::test]
async fn compact_restart_and_continue() -> Result<(), Box<dyn std::error::Error>> {
    if let (Ok(root), Ok(id)) = (
        std::env::var("LOOMIS_TEST_RESTART_ROOT"),
        std::env::var("LOOMIS_TEST_RESTART_ID"),
    ) {
        turn(Path::new(&root), Some(id)).await?;
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("fixture.txt"), "original-body")?;
    let id = turn(root.path(), None).await?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "runtime::sessions::acceptance::compact_restart_and_continue",
        ])
        .env("LOOMIS_TEST_RESTART_ROOT", root.path())
        .env("LOOMIS_TEST_RESTART_ID", id)
        .output()?;
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
    Ok(())
}

/// Two tools share a reply router. Verify that each persisted result owns only
/// its own request ID, regardless of which prompt reaches the UI first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_question_and_plan_approval_keep_distinct_replies()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = CoreConfig::new("fixture", root.path()).auto_title(false);
    config.test_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let runtime = Runtime::build(config).await?;
    let mut events = runtime.spawn();
    let id = super::tests::opened(&runtime).await;
    runtime.set_plan_mode(true);
    std::fs::write(root.path().join(".loomis/plan.md"), "# Test plan")?;

    // Different option indices make a swapped reply visible in both output and replay.
    let question = json!({"question":"Choose","options":["first","second"]});
    let group = json!({"tool_calls":[
        {"id":"question","index":0,"type":"function","function":{"name":"ask_user_question","arguments":question.to_string()}},
        {"id":"plan","index":1,"type":"function","function":{"name":"exit_plan_mode","arguments":"{}"}}
    ]});
    let mut replies = std::collections::HashMap::new();
    runtime.run_agent("review".into());
    let outcome = tokio::time::timeout(Duration::from_secs(10), async {
        exchange(&listener, "200 OK", response(group, "tool_calls", false)).await?;
        while replies.len() < 2 {
            match events.recv().await {
                Some(AgentEvent::InterventionRequired(prompt)) => {
                    let (call, choice) = match prompt.title.as_str() {
                        "Choose" => ("question", 1),
                        "Approve Plan?" => ("plan", 0),
                        _ => return Err("unexpected prompt".into()),
                    };
                    replies.insert(call, (prompt.request_id.clone(), choice));
                    runtime.respond_intervention(
                        prompt.request_id,
                        crate::InterventionResponse {
                            chosen: Some(choice),
                            custom_text: None,
                        },
                    );
                }
                None | Some(AgentEvent::Done) => return Err("missing prompt".into()),
                _ => {}
            }
        }
        exchange(
            &listener,
            "200 OK",
            response(json!({"content":"done"}), "stop", false),
        )
        .await?;
        done(&mut events).await?;
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await;
    // Release blocked tools even when a broken route makes the exchange time out.
    runtime.shutdown_and_wait().await?;
    outcome??;
    assert!(!runtime.plan_mode_active());
    let store = JsonlStore::new(root.path().join(".loomis/threads"));
    let history = load_trajectory(&store, id.parse()?).await?;
    for (_, event) in history.events() {
        if let EventKind::ToolResult {
            message,
            execution,
            status,
            ..
        } = &event.kind
        {
            let call = message
                .body
                .tool_call_id
                .as_deref()
                .ok_or("missing call ID")?;
            let (request, choice) = replies.remove(call).ok_or("unexpected result")?;
            assert_eq!(*status, ToolStatus::Succeeded);
            let [record] = execution.interventions.as_slice() else {
                return Err("expected one intervention per tool".into());
            };
            assert_eq!(record.request_id, request);
            assert_eq!(
                record.outcome,
                agent_oxide::events::InterventionOutcome::Selected(choice)
            );
            if call == "question" {
                assert_eq!(message.body.content, "second");
            }
        }
    }
    assert!(replies.is_empty());
    Ok(())
}

/// The question waits synchronously inside one of two parallel tools. A
/// switch must release the router, drain both results, then reset the UI.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn pending_intervention_drains_on_cancel_switch_and_exit()
-> Result<(), Box<dyn std::error::Error>> {
    for (action, approval) in ["cancel", "switch", "exit"]
        .into_iter()
        .flat_map(|action| [(action, false), (action, true)])
    {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("fixture.txt"), "original-body")?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut config = CoreConfig::new("fixture", root.path()).auto_title(false);
        config.test_endpoint = Some(format!("http://{}", listener.local_addr()?));
        let runtime = Runtime::build(config).await?;
        let mut events = runtime.spawn();
        let first = super::tests::opened(&runtime).await;
        // One prompt runs before dispatch and the other inside the tool task.
        let (name, arguments) = if approval {
            ("shell", json!({"command":"echo first && echo second"}))
        } else {
            ("ask_user_question", json!({"question":"Continue?"}))
        };
        let group = json!({"tool_calls":[
            {"id":"a","type":"function","index":0,"function":{"name":name,"arguments":arguments.to_string()}},
            {"id":"b","type":"function","index":1,"function":{"name":"read","arguments":json!({"file_path":"fixture.txt"}).to_string()}}
        ]});
        runtime.run_agent("question".into());
        tokio::time::timeout(Duration::from_secs(10), async {
            exchange(&listener, "200 OK", response(group, "tool_calls", false)).await?;
            loop {
                match events.recv().await {
                    Some(AgentEvent::InterventionRequired(_)) => break,
                    None | Some(AgentEvent::Done) => return Err("missing intervention".into()),
                    _ => {}
                }
            }
            match action {
                "cancel" => runtime.cancel_generation(),
                "switch" => runtime.clear_conversation(),
                _ => runtime.shutdown(),
            }
            let mut cancelled = false;
            loop {
                match events.recv().await {
                    Some(AgentEvent::Cancelled) if !cancelled => cancelled = true,
                    Some(AgentEvent::Done) if cancelled => break,
                    Some(
                        AgentEvent::RunCompleted { .. }
                        | AgentEvent::RunFailed { .. }
                        | AgentEvent::Done
                        | AgentEvent::Cancelled,
                    )
                    | None => return Err("unexpected terminal".into()),
                    _ => {}
                }
            }
            if action == "switch" {
                assert_ne!(super::tests::opened(&runtime).await, first);
                assert!(
                    !runtime
                        .ui()
                        .memory
                        .read()?
                        .messages()
                        .iter()
                        .any(|message| message.role == Role::Tool)
                );
            }
            runtime.shutdown_and_wait().await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        })
        .await??;
        assert!(events.try_recv().is_err());
        let store = JsonlStore::new(root.path().join(".loomis/threads"));
        let history = load_trajectory(&store, first.parse()?).await?;
        let metrics = crate::RunSnapshot::from_events(history.events().map(|(_, event)| event));
        assert_eq!(
            (metrics.state, metrics.tool_calls, metrics.interventions),
            (crate::RunState::Cancelled, if approval { 0 } else { 2 }, 1)
        );
        assert!(history.unfinished_runs().is_empty());
        assert_eq!(
            history
                .restore_memory()?
                .messages()
                .iter()
                .filter(|body| body.role == Role::Tool)
                .count(),
            2
        );
    }
    Ok(())
}

/// Reject an oversized input before model dispatch. A failed writer cannot
/// emit success on either the run stream or the session command channel.
#[tokio::test]
async fn failed_commit_reaches_ui_and_shutdown() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
    let mut events = runtime.spawn();
    let id = super::tests::opened(&runtime).await;
    runtime.run_agent("x".repeat(agent_oxide::jsonl::MAX_FRAME).into());
    let mut failed = false;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(15), events.recv()).await? {
        match event {
            AgentEvent::RunStarted { .. } => {}
            AgentEvent::RunFailed { .. } if !failed => failed = true,
            AgentEvent::Done if failed => break,
            _ => return Err("unexpected UI event after failed write".into()),
        }
    }
    assert!(failed);
    runtime.send(RuntimeCommand::SaveSession(None));
    assert!(matches!(
        super::tests::receive(&runtime).await,
        SessionNotice::Error(_)
    ));
    assert!(runtime.shutdown_and_wait().await.is_err());
    let store = JsonlStore::new(root.path().join(".loomis/threads"));
    let history = load_trajectory(&store, id.parse()?).await?;
    assert_eq!(history.unfinished_runs().len(), 1);
    assert_eq!(history.events().count(), 1);
    Ok(())
}

/// Shutdown must deliver the local shell result to the UI. Cancellation
/// and shutdown queued behind it must not create a new run.
#[tokio::test]
async fn shutdown_drains_the_original_user_command() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let runtime = Runtime::build(CoreConfig::new("unused", root.path())).await?;
    let mut events = runtime.spawn();
    let id = super::tests::opened(&runtime).await;
    runtime.run_shell("echo final-user-output".into());
    let dispatch = tokio::time::timeout(Duration::from_secs(10), events.recv()).await?;
    assert!(matches!(dispatch, Some(AgentEvent::ToolCall { .. })));
    runtime.cancel_generation();
    runtime.shutdown_and_wait().await?;
    let store = JsonlStore::new(root.path().join(".loomis/threads"));
    let history = load_trajectory(&store, id.parse()?).await?;
    assert!(history.unfinished_runs().is_empty());
    assert!(
        matches!(events.try_recv()?, AgentEvent::ToolSuccessful {output, ..} if output.contains("final-user-output"))
    );
    assert!(
        !history
            .restore_memory()?
            .messages()
            .iter()
            .any(|message| message.role == Role::Tool
                && message.content.text_preview().contains("final-user-output"))
    );
    assert_eq!(
        history
            .events()
            .filter(|(_, event)| matches!(event.kind, EventKind::RunStarted))
            .count(),
        0
    );
    Ok(())
}

/// Inspect two requests and replay to catch duplicate injection and stale results.
#[tokio::test]
async fn shell_output_precedes_prompt_once_without_tool_history()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = CoreConfig::new("fixture", root.path()).auto_title(false);
    config.test_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let runtime = Runtime::build(config).await?;
    let mut events = runtime.spawn();
    super::tests::opened(&runtime).await;
    runtime.run_shell("echo discarded-before-switch".into());
    runtime.clear_conversation();
    let id = super::tests::opened(&runtime).await;
    runtime.run_shell("echo discarded-before-clear".into());
    runtime.send(RuntimeCommand::ClearContext);
    assert_eq!(super::tests::opened(&runtime).await, id);
    runtime.run_shell("echo local-result".into());
    runtime.run_shell("exit 7".into());
    for prompt in ["explain", "continue"] {
        runtime.run_agent(prompt.into());
        let reply = response(json!({"content":"done"}), "stop", false);
        let (completed, request) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(done(&mut events), exchange(&listener, "200 OK", reply))
        })
        .await?;
        completed?;
        let request = request?;
        let messages = request["messages"].as_array().ok_or("missing messages")?;
        assert!(!request.to_string().contains("discarded-before"));
        assert!(messages.iter().all(|m| m["role"] != "tool"));
        let users: Vec<_> = messages.iter().filter(|m| m["role"] == "user").collect();
        assert_eq!(users.len(), if prompt == "explain" { 3 } else { 4 });
        assert!(
            users[0]["content"]
                .as_str()
                .is_some_and(|s| s.contains("local-result"))
        );
        assert!(
            users[1]["content"]
                .as_str()
                .is_some_and(|s| s.contains("failure"))
        );
        assert_eq!(users[2]["content"], "explain");
    }
    runtime.shutdown_and_wait().await?;
    let store = JsonlStore::new(root.path().join(".loomis/threads"));
    let history = load_trajectory(&store, id.parse()?).await?;
    assert_eq!(
        history
            .restore_memory()?
            .messages()
            .iter()
            .filter(|m| m.role == Role::User
                && m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with("[Local shell]"))
            .count(),
        2
    );
    Ok(())
}

/// Accept the two requests in either order. Hold the Flash response until
/// the primary turn completes to prove the driver does not block on naming.
#[tokio::test]
async fn first_prompt_names_only_its_original_untitled_session()
-> Result<(), Box<dyn std::error::Error>> {
    for scenario in ["success", "manual", "switch", "failure"] {
        let root = tempfile::tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut config = CoreConfig::new("fixture", root.path()).flash_model("title-model");
        config.test_endpoint = Some(format!("http://{}", listener.local_addr()?));
        let runtime = Runtime::build(config).await?;
        let mut events = runtime.spawn();
        let original = super::tests::opened(&runtime).await;
        runtime.run_agent("Explain Rust ownership".into());
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut title_socket = None;
            for _ in 0..2 {
                let (mut socket, request) = read_request(&listener).await?;
                if request["model"] == "title-model" {
                    assert_eq!(request["thinking"]["type"], "disabled");
                    assert_eq!(request["max_tokens"], 96);
                    assert_eq!(request["messages"].as_array().map(Vec::len), Some(2));
                    assert_eq!(request["messages"][1]["content"], "Explain Rust ownership");
                    assert!(request["tools"].is_null());
                    title_socket = Some(socket);
                } else {
                    respond(
                        &mut socket,
                        "200 OK",
                        response(json!({"content":"done"}), "stop", false),
                    )
                    .await?;
                }
            }
            done(&mut events).await?;
            let mut socket = title_socket.ok_or("missing Flash request")?;
            match scenario {
                "manual" => {
                    runtime.send(RuntimeCommand::SaveSession(Some("Manual".into())));
                    assert!(matches!(
                        super::tests::receive(&runtime).await,
                        SessionNotice::Saved(_)
                    ));
                }
                "switch" => {
                    runtime.clear_conversation();
                    assert_ne!(super::tests::opened(&runtime).await, original);
                }
                _ => {}
            }
            let reply = response(
                json!({"role":"assistant","content":"Rust ownership"}),
                "stop",
                true,
            );
            // A cancelled request may already have closed the loopback connection.
            let sent = if scenario == "failure" {
                respond(&mut socket, "400 Bad Request", "{}".into()).await
            } else {
                respond(&mut socket, "200 OK", reply).await
            };
            if matches!(scenario, "success" | "failure") {
                sent?;
            }
            if scenario == "success" {
                while runtime
                    .inner
                    .sessions
                    .store
                    .metadata(original.parse()?)
                    .await?
                    .title
                    .is_none()
                {
                    tokio::task::yield_now().await;
                }
            }
            if scenario == "switch" {
                runtime.send(RuntimeCommand::ListSessions);
                let SessionNotice::Listed(rows) = super::tests::receive(&runtime).await else {
                    return Err("missing session list".into());
                };
                assert!(rows.iter().all(|(_, title)| title.is_none()));
                runtime.send(RuntimeCommand::OpenSession(original.clone()));
                assert_eq!(super::tests::opened(&runtime).await, original);
            }
            // A second turn must still succeed and never trigger another title request.
            runtime.run_agent("Continue".into());
            let request = exchange(
                &listener,
                "200 OK",
                response(json!({"content":"done"}), "stop", false),
            )
            .await?;
            assert_eq!(request["model"], crate::config::DEFAULT_MODEL);
            done(&mut events).await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        })
        .await??;
        runtime.shutdown_and_wait().await?;
        let store = JsonlStore::new(root.path().join(".loomis/threads"));
        let expected = match scenario {
            "success" => Some("Rust ownership"),
            "manual" => Some("Manual"),
            _ => None,
        };
        assert_eq!(
            store.metadata(original.parse()?).await?.title.as_deref(),
            expected
        );
    }
    Ok(())
}
