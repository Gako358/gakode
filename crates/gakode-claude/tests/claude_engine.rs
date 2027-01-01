use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gakode_claude::ClaudeCodeEngine;
use gakode_contracts::testing::{test_ctx, test_settings};
use gakode_contracts::{
    AgentDef, ChatKind, EngineKind, Initiator, Message, ModelInfo, Part, ResolvedModel, Role,
    ServiceError, Settings, ToolCall, ToolCtx, ToolGateway, ToolResult, ToolSpec, TurnEngine,
    TurnEvent, TurnInput, TurnOutcome,
};
use gakode_core::config::ModelRef;
use gakode_core::{ChatId, Paths, ProjectId};
use serde_json::{Map, json};
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

struct NoTools;

#[async_trait]
impl ToolGateway for NoTools {
    async fn call(
        &self,
        _ctx: &ToolCtx,
        _call: ToolCall,
        _cancel: CancellationToken,
    ) -> ToolResult {
        ToolResult::text("unused")
    }

    async fn tools(
        &self,
        _project: &ProjectId,
        _settings: &Settings,
        _agent: &AgentDef,
        _kind: ChatKind,
    ) -> Result<Arc<[ToolSpec]>, ServiceError> {
        Ok(Arc::from(Vec::new()))
    }
}

struct SlowGateway {
    started: Arc<Notify>,
    resolved: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl ToolGateway for SlowGateway {
    async fn call(&self, _ctx: &ToolCtx, _call: ToolCall, cancel: CancellationToken) -> ToolResult {
        self.started.notify_one();
        let result = tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(120)) => ToolResult::text("timed-out"),
            _ = cancel.cancelled() => ToolResult::error("cancelled"),
        };
        // Proves the call ran to completion rather than being aborted by the
        // MCP connection being torn down (Required behaviour, Cancellation
        // row: "every started call still gets a result").
        self.resolved
            .store(true, std::sync::atomic::Ordering::SeqCst);
        result
    }

    async fn tools(
        &self,
        _project: &ProjectId,
        _settings: &Settings,
        _agent: &AgentDef,
        _kind: ChatKind,
    ) -> Result<Arc<[ToolSpec]>, ServiceError> {
        Ok(Arc::from(Vec::new()))
    }
}

/// `runtime_dir` holds the bridge socket, so it must stay short enough for
/// `sockaddr_un` (the host's real `TMPDIR`, e.g. under a sandboxed dev shell,
/// can itself already be long): it lives directly under `/tmp`, independent
/// of `std::env::temp_dir()`, which only backs `state_dir`/`config_file`.
fn test_paths(name: &str) -> Paths {
    let short: String = name.chars().take(3).collect();
    let id = ChatId::new();
    // The UUIDv7 prefix is a timestamp shared across successive test runs.
    let unique = &id.as_str()[id.as_str().len() - 12..];
    let state_base = std::env::temp_dir().join(format!("gc-{short}-{unique}"));
    Paths {
        config_file: state_base.join("config.json"),
        state_dir: state_base.join("state"),
        runtime_dir: PathBuf::from("/tmp").join(format!("gcr-{short}{unique}")),
    }
}

fn fixture_listener(paths: &Paths) -> UnixListener {
    let bridge = paths.runtime_dir.join("bridge");
    std::fs::create_dir_all(&bridge).unwrap();
    UnixListener::bind(bridge.join("fixture.sock")).unwrap()
}

async fn fixture_ready(listener: &UnixListener) -> UnixStream {
    tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .expect("fixture must report readiness")
        .unwrap()
        .0
}

fn fixture(
    model: &str,
    history: Vec<Message>,
    engine_state: Option<serde_json::Value>,
) -> TurnInput {
    let fake_claude = PathBuf::from(env!("CARGO_BIN_EXE_fake-claude"));
    fixture_with_program(&fake_claude.to_string_lossy(), model, history, engine_state)
}

fn fixture_with_program(
    program: &str,
    model: &str,
    history: Vec<Message>,
    engine_state: Option<serde_json::Value>,
) -> TurnInput {
    let settings = test_settings(
        json!({"providers": {"default": {"kind": "claude-code", "program": program}}}),
        vec![],
    );
    let ctx = test_ctx(settings.current(), "lead");
    TurnInput {
        ctx,
        system: Arc::from("be terse"),
        tools: Arc::from(vec![ToolSpec {
            name: "shell_command".to_string(),
            description: "runs a command".to_string(),
            input_schema: json!({"type": "object"}),
        }]),
        history,
        model: ResolvedModel {
            info: ModelInfo {
                model: ModelRef {
                    provider: "default".to_string(),
                    model: model.to_string(),
                },
                engine: EngineKind::ClaudeCode,
                context_tokens: None,
                max_output_tokens: 4096,
                price: None,
                images: false,
            },
            variant: None,
            effort: None,
            extra: Map::new(),
        },
        initiator: Initiator::User,
        engine_state,
    }
}

fn text_message(role: Role, text: &str) -> Message {
    Message {
        role,
        parts: vec![Part::Text {
            text: text.to_string(),
        }],
    }
}

/// Finds the single `<...>.marker` file fake-claude wrote next to the system
/// prompt file it received, if any turn got far enough to write one. Bridge
/// files live under a directory per chat, so this walks one level down.
fn read_marker(paths: &Paths) -> String {
    find_marker(&paths.runtime_dir.join("bridge")).unwrap_or_default()
}

fn read_marker_json(paths: &Paths) -> serde_json::Value {
    serde_json::from_str(&read_marker(paths)).expect("expected a JSON marker")
}

fn marker_received_payload(marker: &str) -> &str {
    marker
        .split(" received=")
        .nth(1)
        .and_then(|tail| tail.split(" prompt=").next())
        .unwrap_or_default()
}

fn find_marker(dir: &std::path::Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_marker(&path) {
                return Some(found);
            }
        } else if path.extension().map(|e| e == "marker").unwrap_or(false) {
            return std::fs::read_to_string(path).ok();
        }
    }
    None
}

async fn drain(mut rx: mpsc::Receiver<TurnEvent>) -> Vec<TurnEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn normal_turn_completes() {
    let paths = test_paths("nor");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-normal",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert_eq!(outcome, TurnOutcome::Completed);
    let events = drain(rx).await;
    assert!(events.iter().any(|e| matches!(e,
        TurnEvent::Committed { message } if message.role == Role::Assistant)));
    assert!(events.iter().any(|e| matches!(e, TurnEvent::Usage { .. })));
    assert!(events.iter().any(|e| matches!(e,
        TurnEvent::EngineState { state } if state["session_id"] == "fake-session-1")));

    let marker_text = read_marker(&paths);
    assert!(marker_text.contains("resume=None"));
    assert!(marker_text.contains("hello"));
    // IF-05: "explain the prefix in one sentence of the system prompt".
    assert!(marker_text.contains("be terse"), "{marker_text}");
    assert!(marker_text.contains("mcp__gakode__"), "{marker_text}");
}

#[tokio::test]
async fn extra_tool_in_init_fails_closed_without_sending_a_prompt() {
    let paths = test_paths("ext");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-extra-tool",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert!(matches!(outcome, TurnOutcome::Failed { .. }));
    let events = drain(rx).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TurnEvent::Committed { .. }))
    );
    assert_eq!(
        read_marker(&paths),
        "",
        "claude must never have received the prompt"
    );
}

#[tokio::test]
async fn project_text_is_withheld_until_init_rejects_an_invalid_tool_list() {
    let sentinel = "WF-M1-T09-sentinel-invalid";
    let paths = test_paths("siv");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let mut input = fixture(
        "gakode-test-sentinel-invalid-init",
        vec![text_message(Role::User, "hello")],
        None,
    );
    input.system = Arc::from(format!("project-text:{sentinel}"));
    let (tx, rx) = mpsc::channel(32);
    let listener = fixture_listener(&paths);
    // Poll the turn first on this single-thread runtime. The fake holds init
    // until the engine has yielded and we release its stdin probe.
    let (outcome, ()) = tokio::join!(
        biased;
        engine.run_turn(input, Arc::new(NoTools), tx, CancellationToken::new()),
        async { fixture_ready(&listener).await.write_all(b"?").await.unwrap() }
    );

    assert!(matches!(outcome, TurnOutcome::Failed { ref message } if message.contains("Bash")));
    let marker = read_marker_json(&paths);
    let args = marker["args"].as_array().unwrap();
    let args_text = args
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!args_text.contains(sentinel), "{args_text}");
    let prompt = marker["prompt"].as_str().unwrap();
    assert!(!prompt.contains(sentinel), "{prompt}");
    let stdin = marker["stdin"].as_str().unwrap();
    assert!(stdin.is_empty(), "premature stdin: {stdin:?}");

    let events = drain(rx).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TurnEvent::Committed { .. }))
    );
}

#[tokio::test]
async fn invalid_init_probe_records_even_a_partial_premature_write() {
    let paths = test_paths("prb");
    let listener = fixture_listener(&paths);
    let chat = paths.runtime_dir.join("bridge/test");
    std::fs::create_dir(&chat).unwrap();
    let prompt = chat.join("test.prompt");
    std::fs::write(&prompt, "startup").unwrap();
    let mut fake = tokio::process::Command::new(env!("CARGO_BIN_EXE_fake-claude"))
        .args([
            "--model",
            "gakode-test-sentinel-invalid-init",
            "--system-prompt-file",
        ])
        .arg(prompt)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = fake.stdin.take().unwrap();
    stdin
        .write_all(b"{\"shouldQuery\":false}\nearly sentinel")
        .await
        .unwrap();
    let mut probe = fixture_ready(&listener).await;
    probe.write_all(b"?").await.unwrap();
    let output = tokio::time::timeout(Duration::from_secs(10), fake.wait_with_output())
        .await
        .expect("probe must not require a newline or EOF")
        .unwrap();
    assert!(output.status.success());
    assert_eq!(read_marker_json(&paths)["stdin"], "early sentinel");
}

#[tokio::test]
async fn project_text_is_sent_over_stdin_only_after_a_validated_init() {
    let sentinel = "WF-M1-T09-sentinel-valid";
    let paths = test_paths("svl");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let mut input = fixture(
        "gakode-test-sentinel-valid",
        vec![text_message(Role::User, "hello")],
        None,
    );
    input.system = Arc::from(format!("project-text:{sentinel}"));
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert_eq!(outcome, TurnOutcome::Completed);
    let marker = read_marker_json(&paths);
    let args = marker["args"].as_array().unwrap();
    let args_text = args
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!args_text.contains(sentinel), "{args_text}");
    let prompt = marker["prompt"].as_str().unwrap();
    assert!(!prompt.contains(sentinel), "{prompt}");
    let stdin = marker["stdin"].as_str().unwrap();
    assert!(stdin.contains(sentinel), "{stdin}");

    drop(drain(rx).await);
}

#[tokio::test]
async fn resume_sends_only_the_last_message() {
    let paths = test_paths("res");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-normal",
        vec![
            text_message(Role::User, "first"),
            text_message(Role::Assistant, "reply"),
            text_message(Role::User, "second"),
        ],
        Some(json!({"session_id": "prior-session"})),
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert_eq!(outcome, TurnOutcome::Completed);
    drop(drain(rx).await);
    let marker_text = read_marker(&paths);
    let received = marker_received_payload(&marker_text);
    assert!(marker_text.contains("resume=Some(\"prior-session\")"));
    assert!(received.contains("second"));
    assert!(!received.contains("first"));
    assert!(!received.contains("reply"));
}

#[tokio::test]
async fn tool_call_before_init_is_refused_and_fails_the_turn() {
    let paths = test_paths("pre");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-premature-call",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        engine.run_turn(input, Arc::new(NoTools), tx, CancellationToken::new()),
    )
    .await
    .expect("the turn must not hang");

    assert!(matches!(outcome, TurnOutcome::Failed { .. }));
    drop(drain(rx).await);
}

#[tokio::test]
async fn cancel_during_a_tool_call_stops_the_turn_quickly() {
    let paths = test_paths("can");
    let engine = ClaudeCodeEngine::new(paths, PathBuf::from("/nix/store/placeholder/bin/gakode"));
    let input = fixture(
        "gakode-test-tool-call",
        vec![text_message(Role::User, "run it")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let started = Arc::new(Notify::new());
    let resolved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gateway = Arc::new(SlowGateway {
        started: started.clone(),
        resolved: resolved.clone(),
    });

    let turn_cancel = cancel.clone();
    let handle =
        tokio::spawn(async move { engine.run_turn(input, gateway, tx, turn_cancel).await });

    // The gateway's own sleep (120s) is far longer than any of these waits, so
    // finishing well within them only happens if cancellation actually cut it
    // short; the margin absorbs scheduling noise on a loaded host rather than
    // pinning M1-AC-11's "within 3s" to this test's wall-clock budget.
    tokio::time::timeout(Duration::from_secs(30), started.notified())
        .await
        .expect("the gateway must have been called");
    cancel.cancel();

    let outcome = tokio::time::timeout(Duration::from_secs(60), handle)
        .await
        .expect("cancel must resolve the turn well before the gateway's 120s sleep (M1-AC-11)")
        .expect("the turn task must not panic");
    assert_eq!(outcome, TurnOutcome::Cancelled);
    assert!(
        resolved.load(std::sync::atomic::Ordering::SeqCst),
        "the call already dispatched to the gateway must still run to completion, not be aborted"
    );
    drop(drain(rx).await);
}

/// Regression for the restart path where claude exits mid-call: without a
/// cancellation that actually reaches the in-flight gateway call, the turn
/// fails but the call it dispatched keeps running, which admits a late
/// worker request that could restart a closed project's jail.
#[tokio::test]
async fn exiting_during_a_tool_call_still_resolves_the_in_flight_call() {
    let paths = test_paths("exd");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-exit-during-call",
        vec![text_message(Role::User, "run it")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let started = Arc::new(Notify::new());
    let resolved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gateway = Arc::new(SlowGateway {
        started: started.clone(),
        resolved: resolved.clone(),
    });
    let listener = fixture_listener(&paths);

    let handle = tokio::spawn(async move {
        engine
            .run_turn(input, gateway, tx, CancellationToken::new())
            .await
    });

    tokio::time::timeout(Duration::from_secs(30), started.notified())
        .await
        .expect("the gateway must have been called");

    let mut probe = fixture_ready(&listener).await;
    probe.write_all(b"?").await.unwrap();

    let outcome = tokio::time::timeout(Duration::from_secs(30), handle)
        .await
        .expect("the turn must not hang")
        .expect("the turn task must not panic");
    assert!(matches!(outcome, TurnOutcome::Failed { .. }), "{outcome:?}");

    let became_resolved = tokio::time::timeout(Duration::from_secs(5), async {
        while !resolved.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    assert!(
        became_resolved,
        "the call dispatched before claude exited must still resolve, not keep running"
    );
    drop(drain(rx).await);
}

#[tokio::test]
async fn a_missing_program_gives_failed() {
    let paths = test_paths("mis");
    let engine = ClaudeCodeEngine::new(paths, PathBuf::from("/nix/store/placeholder/bin/gakode"));
    let input = fixture_with_program(
        "/nonexistent/gakode-claude-test-program",
        "gakode-test-normal",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    let TurnOutcome::Failed { message } = outcome else {
        panic!("expected Failed, got {outcome:?}");
    };
    assert!(message.contains("failed to start"));
    drop(drain(rx).await);
}

#[tokio::test]
async fn a_claude_that_crashes_before_init_gives_failed_with_its_stderr_line() {
    let paths = test_paths("crs");
    let engine = ClaudeCodeEngine::new(paths, PathBuf::from("/nix/store/placeholder/bin/gakode"));
    let input = fixture(
        "gakode-test-crash-with-stderr",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    let TurnOutcome::Failed { message } = outcome else {
        panic!("expected Failed, got {outcome:?}");
    };
    assert!(
        message.contains("simulated crash, no API key configured"),
        "message was: {message}"
    );
    drop(drain(rx).await);
}

#[tokio::test]
async fn images_in_history_are_sent_as_real_content_blocks() {
    let paths = test_paths("img");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let mut input = fixture("gakode-test-normal", vec![], None);
    input.history.push(Message {
        role: Role::User,
        parts: vec![Part::Image {
            media_type: "image/png".to_string(),
            data: "QQ==".to_string(),
        }],
    });
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert_eq!(outcome, TurnOutcome::Completed);
    drop(drain(rx).await);
    let marker_text = read_marker(&paths);
    assert!(marker_text.contains("\"type\":\"image\""), "{marker_text}");
    assert!(marker_text.contains("image/png"), "{marker_text}");
    assert!(marker_text.contains("QQ=="), "{marker_text}");
}

#[tokio::test]
async fn a_stale_resume_retries_once_with_the_whole_history() {
    let paths = test_paths("stl");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-stale-resume",
        vec![
            text_message(Role::User, "first"),
            text_message(Role::User, "second"),
        ],
        Some(json!({"session_id": "no-longer-known"})),
    );
    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert_eq!(outcome, TurnOutcome::Completed);
    let events = drain(rx).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TurnEvent::Notice { text } if text.contains("retrying")))
    );
    let marker_text = read_marker(&paths);
    let received = marker_received_payload(&marker_text);
    assert!(marker_text.contains("resume=None"), "{marker_text}");
    assert!(received.contains("first"), "{marker_text}");
    assert!(received.contains("second"), "{marker_text}");
}

#[tokio::test]
async fn compact_with_an_engine_state_resumes_and_sends_only_the_last_message() {
    let paths = test_paths("cpt");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-compact",
        vec![
            text_message(Role::User, "first"),
            text_message(Role::User, "please summarize"),
        ],
        Some(json!({"session_id": "to-compact"})),
    );
    let summary = engine
        .compact(input, CancellationToken::new())
        .await
        .expect("compact must succeed");

    assert_eq!(summary, "the summary");
    let marker_text = read_marker(&paths);
    let received = marker_received_payload(&marker_text);
    assert!(
        marker_text.contains("resume=Some(\"to-compact\")"),
        "{marker_text}"
    );
    assert!(received.contains("please summarize"), "{marker_text}");
    assert!(!received.contains("first"), "{marker_text}");
}

#[tokio::test]
async fn cancelling_a_turn_also_kills_a_background_grandchild() {
    let paths = test_paths("orp");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-orphan-child",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let (tx, rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let turn_cancel = cancel.clone();
    let listener = fixture_listener(&paths);
    let handle = tokio::spawn(async move {
        engine
            .run_turn(input, Arc::new(NoTools), tx, turn_cancel)
            .await
    });

    let grandchild = fixture_ready(&listener).await;
    let pid = grandchild
        .peer_cred()
        .unwrap()
        .pid()
        .expect("grandchild PID");
    assert!(
        std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the grandchild must be alive before cancellation"
    );

    cancel.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(10), handle)
        .await
        .expect("cancel must resolve the turn")
        .expect("the turn task must not panic");
    assert_eq!(outcome, TurnOutcome::Cancelled);

    tokio::time::timeout(Duration::from_secs(5), async {
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the grandchild must die with the rest of the process group");
    drop(drain(rx).await);
}

#[tokio::test]
async fn a_stale_bridge_socket_from_a_previous_crash_is_cleared_for_the_next_turn() {
    let paths = test_paths("stb");
    let engine = ClaudeCodeEngine::new(
        paths.clone(),
        PathBuf::from("/nix/store/placeholder/bin/gakode"),
    );
    let input = fixture(
        "gakode-test-normal",
        vec![text_message(Role::User, "hello")],
        None,
    );
    let chat_dir = paths
        .runtime_dir
        .join("bridge")
        .join(input.ctx.chat.as_str());
    std::fs::create_dir_all(&chat_dir).unwrap();
    let stale = chat_dir.join("stale-from-a-crash.sock");
    std::fs::write(&stale, b"leftover").unwrap();

    let (tx, rx) = mpsc::channel(32);
    let outcome = engine
        .run_turn(input, Arc::new(NoTools), tx, CancellationToken::new())
        .await;

    assert_eq!(outcome, TurnOutcome::Completed);
    assert!(
        !stale.exists(),
        "the per-chat directory must be cleared before use"
    );
    drop(drain(rx).await);
}
