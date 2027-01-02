use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use gakode_contracts::testing::{FakeGateway, FakeModel, FakeRegistry, test_ctx, test_settings};
use gakode_contracts::{
    AgentDef, ChatKind, EngineKind, Initiator, Message, ModelClient, ModelError, ModelErrorKind,
    ModelEvent, ModelInfo, ModelRequest, ModelStream, Part, ResolvedModel, Role, ServiceError,
    Settings, ToolCall, ToolCtx, ToolGateway, ToolResult, ToolSpec, ToolStatus, TurnEngine,
    TurnEvent, TurnInput, TurnOutcome, Usage,
};
use gakode_core::config::ModelRef;
use gakode_core::{CallId, ProjectId};
use gakode_engine::NativeEngine;

/// A `ModelClient` whose stream yields a fixed, possibly empty sequence of items and then
/// goes silent forever, simulating a provider that stops responding mid-request.
struct ScriptedThenSilentModel {
    items: Arc<std::sync::Mutex<std::collections::VecDeque<Result<ModelEvent, ModelError>>>>,
}

impl ScriptedThenSilentModel {
    fn new(items: Vec<Result<ModelEvent, ModelError>>) -> Self {
        Self {
            items: Arc::new(std::sync::Mutex::new(items.into())),
        }
    }
}

#[async_trait::async_trait]
impl ModelClient for ScriptedThenSilentModel {
    async fn stream(
        &self,
        _req: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<ModelStream, ModelError> {
        let items = Arc::clone(&self.items);
        Ok(Box::pin(futures_util::stream::poll_fn(
            move |_cx| match items.lock().unwrap().pop_front() {
                Some(item) => Poll::Ready(Some(item)),
                None => Poll::Pending,
            },
        )))
    }
}

struct BlockingGateway {
    active: Arc<AtomicUsize>,
}

impl BlockingGateway {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            active: Arc::new(AtomicUsize::new(0)),
        })
    }

    fn active_calls(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }
}

struct ActiveCallGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl ToolGateway for BlockingGateway {
    async fn call(
        &self,
        _ctx: &ToolCtx,
        _call: ToolCall,
        _cancel: CancellationToken,
    ) -> ToolResult {
        self.active.fetch_add(1, Ordering::SeqCst);
        let _active_guard = ActiveCallGuard {
            active: Arc::clone(&self.active),
        };
        futures_util::future::pending::<()>().await;
        ToolResult::text("unreachable")
    }

    async fn tools(
        &self,
        _project: &ProjectId,
        _settings: &Settings,
        _agent: &AgentDef,
        _kind: ChatKind,
    ) -> Result<Arc<[ToolSpec]>, ServiceError> {
        Ok(Vec::<ToolSpec>::new().into())
    }
}

async fn run_within(
    limit: Duration,
    engine: &NativeEngine,
    input: TurnInput,
    gateway: Arc<dyn gakode_contracts::ToolGateway>,
    cancel: CancellationToken,
) -> (TurnOutcome, Vec<TurnEvent>) {
    tokio::time::timeout(limit, run(engine, input, gateway, cancel))
        .await
        .expect("run_turn did not finish in time")
}

fn model_info(context_tokens: Option<u32>) -> ModelInfo {
    ModelInfo {
        model: ModelRef {
            provider: "test".into(),
            model: "model-x".into(),
        },
        engine: EngineKind::Native,
        context_tokens,
        max_output_tokens: 4096,
        price: None,
        images: false,
    }
}

fn resolved(info: ModelInfo) -> ResolvedModel {
    ResolvedModel {
        info,
        variant: None,
        effort: None,
        extra: Default::default(),
    }
}

fn turn_input(model: ResolvedModel) -> TurnInput {
    let settings = test_settings(json!({}), vec![]);
    let ctx = test_ctx(settings.current(), "demo");
    TurnInput {
        ctx,
        system: Arc::from("you are a test agent"),
        tools: Arc::from(Vec::<ToolSpec>::new()),
        history: vec![Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "hello".into(),
            }],
        }],
        model,
        initiator: Initiator::User,
        engine_state: None,
    }
}

fn text_part(text: &str) -> Part {
    Part::Text { text: text.into() }
}

fn tool_call_part(name: &str, args: serde_json::Value) -> (ToolCall, Part) {
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "p1".into(),
        name: name.into(),
        args,
    };
    (call.clone(), Part::ToolCall { call })
}

async fn run(
    engine: &NativeEngine,
    input: TurnInput,
    gateway: Arc<dyn gakode_contracts::ToolGateway>,
    cancel: CancellationToken,
) -> (TurnOutcome, Vec<TurnEvent>) {
    let (tx, mut rx) = mpsc::channel(64);
    let outcome = engine.run_turn(input, gateway, tx, cancel).await;
    let mut collected = Vec::new();
    while let Ok(event) = rx.try_recv() {
        collected.push(event);
    }
    (outcome, collected)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_tool_calls_keep_call_order() {
    let (slow_call, slow_part) = tool_call_part("slow", json!({}));
    let (fast_call, fast_part) = tool_call_part("fast", json!({}));

    let fake_model = FakeModel::new(vec![
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: slow_part,
            }),
            Ok(ModelEvent::PartDone {
                index: 1,
                part: fast_part,
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::ToolUse,
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("done"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
    ]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);

    let gateway = FakeGateway::new(vec![], |call| {
        if call.name == "slow" {
            std::thread::sleep(Duration::from_millis(80));
            ToolResult::text("slow-done")
        } else {
            std::thread::sleep(Duration::from_millis(10));
            ToolResult::text("fast-done")
        }
    });

    let input = turn_input(resolved(model_info(None)));
    let started = Instant::now();
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;
    let elapsed = started.elapsed();

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert!(
        elapsed < Duration::from_millis(85),
        "expected overlapped tool calls, took {elapsed:?}"
    );

    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    match (&tool_outputs.parts[0], &tool_outputs.parts[1]) {
        (Part::ToolOutput { call_id: a, .. }, Part::ToolOutput { call_id: b, .. }) => {
            assert_eq!(*a, slow_call.id);
            assert_eq!(*b, fast_call.id);
        }
        other => panic!("unexpected parts: {other:?}"),
    }
}

#[tokio::test]
async fn retry_after_streamed_text_restarts_the_step() {
    let fake_model = FakeModel::new(vec![
        vec![
            Ok(ModelEvent::TextDelta {
                index: 0,
                text: "partial".into(),
            }),
            Err(ModelError {
                kind: ModelErrorKind::Overloaded,
                status: None,
                message: "overloaded".into(),
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("final"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
    ]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert_eq!(fake_model.requests().len(), 2);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TurnEvent::StepRestarted { step: 1 }))
    );
}

#[tokio::test]
async fn a_tool_name_is_sent_once_per_call() {
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::ToolCallDelta {
            index: 0,
            name: Some("read_file".into()),
            json: "{\"pa".into(),
        }),
        Ok(ModelEvent::ToolCallDelta {
            index: 0,
            name: Some("read_file".into()),
            json: "th\":\"a\"}".into(),
        }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::EndTurn,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (_, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    let names: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::ToolCallDelta { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["read_file".to_string(), String::new()]);
}

#[tokio::test]
async fn retry_after_streamed_tool_call_restarts_the_step() {
    let fake_model = FakeModel::new(vec![
        vec![
            Ok(ModelEvent::ToolCallDelta {
                index: 0,
                name: Some("read_file".into()),
                json: "{}".into(),
            }),
            Err(ModelError {
                kind: ModelErrorKind::Overloaded,
                status: None,
                message: "overloaded".into(),
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("final"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
    ]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert_eq!(fake_model.requests().len(), 2);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TurnEvent::StepRestarted { step: 1 }))
    );
}

#[tokio::test]
async fn context_too_long_compacts_once_then_fails() {
    let fake_model = FakeModel::new(vec![
        vec![Err(ModelError {
            kind: ModelErrorKind::ContextTooLong,
            status: None,
            message: "too long".into(),
        })],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("a short summary"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
        vec![Err(ModelError {
            kind: ModelErrorKind::ContextTooLong,
            status: None,
            message: "still too long".into(),
        })],
    ]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    match outcome {
        TurnOutcome::Failed { message } => assert_eq!(message, "context too long after compaction"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(fake_model.requests().len(), 3);
    let compacted = events
        .iter()
        .filter(|e| matches!(e, TurnEvent::Compacted { .. }))
        .count();
    assert_eq!(compacted, 1);
}

#[tokio::test]
async fn cancel_during_a_call_returns_a_cancelled_result() {
    let (call, part) = tool_call_part("edit_file", json!({}));
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone { index: 0, part }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::ToolUse,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);

    let cancel = CancellationToken::new();
    let cancel_in_gateway = cancel.clone();
    let gateway = FakeGateway::new(vec![], move |_| {
        cancel_in_gateway.cancel();
        ToolResult {
            status: ToolStatus::Cancelled,
            content: vec![],
            display: None,
        }
    });

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, cancel).await;

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    assert_eq!(fake_model.requests().len(), 1);
    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    match &tool_outputs.parts[0] {
        Part::ToolOutput {
            call_id, result, ..
        } => {
            assert_eq!(*call_id, call.id);
            assert_eq!(result.status, ToolStatus::Cancelled);
        }
        other => panic!("unexpected part: {other:?}"),
    }
}

#[tokio::test]
async fn invalid_json_arguments_flow_through_as_a_gateway_error() {
    let (call, part) = tool_call_part("edit_file", json!({"_invalid": "not valid json"}));
    let fake_model = FakeModel::new(vec![
        vec![
            Ok(ModelEvent::PartDone { index: 0, part }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::ToolUse,
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("ok"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
    ]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |call| {
        if call.args.get("_invalid").is_some() {
            ToolResult::error("invalid arguments")
        } else {
            ToolResult::text("ok")
        }
    });

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    match &tool_outputs.parts[0] {
        Part::ToolOutput {
            call_id, result, ..
        } => {
            assert_eq!(*call_id, call.id);
            assert_eq!(result.status, ToolStatus::Error);
        }
        other => panic!("unexpected part: {other:?}"),
    }
}

#[tokio::test]
async fn proactive_compaction_replaces_history_between_steps() {
    let (call, part) = tool_call_part("read_file", json!({}));
    let fake_model = FakeModel::new(vec![
        vec![
            Ok(ModelEvent::PartDone { index: 0, part }),
            Ok(ModelEvent::Usage {
                usage: Usage {
                    input: 85,
                    output: 5,
                    cache_read: 0,
                    cache_write: 0,
                },
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::ToolUse,
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("the summary"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("final answer"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
    ]);
    let registry = FakeRegistry::new(model_info(Some(100)), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("ok"));

    let input = turn_input(resolved(model_info(Some(100))));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    let _ = call;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TurnEvent::Compacted { .. }))
            .count(),
        1
    );
    let requests = fake_model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].messages.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_ends_the_turn_while_the_model_stream_is_silent() {
    let registry = FakeRegistry::new(
        model_info(None),
        Arc::new(ScriptedThenSilentModel::new(vec![])),
    );
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let cancel = CancellationToken::new();
    let cancel_in_background = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_in_background.cancel();
    });

    let input = turn_input(resolved(model_info(None)));
    let started = Instant::now();
    let (outcome, events) =
        run_within(Duration::from_secs(5), &engine, input, gateway, cancel).await;

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cancel took too long against a silent stream: {:?}",
        started.elapsed()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TurnEvent::Committed { .. })),
        "a step that never produced a stop event must never be committed"
    );
}

#[tokio::test]
async fn cancel_ends_the_turn_during_a_long_retry_delay() {
    let fake_model = FakeModel::new(vec![vec![Err(ModelError {
        kind: ModelErrorKind::RateLimited {
            retry_after_ms: Some(5_000),
        },
        status: None,
        message: "rate limited".into(),
    })]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let cancel = CancellationToken::new();
    let cancel_in_background = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel_in_background.cancel();
    });

    let input = turn_input(resolved(model_info(None)));
    let started = Instant::now();
    let (outcome, _events) =
        run_within(Duration::from_secs(5), &engine, input, gateway, cancel).await;

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cancel took too long during a retry delay: {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_while_the_gateway_ignores_the_token_still_gives_every_call_a_result() {
    let (fast_call, fast_part) = tool_call_part("fast", json!({}));
    let (ignoring_call, ignoring_part) = tool_call_part("ignores_cancel", json!({}));
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone {
            index: 0,
            part: fast_part,
        }),
        Ok(ModelEvent::PartDone {
            index: 1,
            part: ignoring_part,
        }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::ToolUse,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);

    let gateway = FakeGateway::new(vec![], |call| {
        if call.name == "ignores_cancel" {
            std::thread::sleep(Duration::from_millis(900));
            ToolResult::text("finally-done")
        } else {
            ToolResult::text("fast-done")
        }
    });

    let cancel = CancellationToken::new();
    let cancel_in_background = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_in_background.cancel();
    });

    let input = turn_input(resolved(model_info(None)));
    let started = Instant::now();
    let (outcome, events) =
        run_within(Duration::from_secs(5), &engine, input, gateway, cancel).await;
    let elapsed = started.elapsed();

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    assert!(
        elapsed < Duration::from_millis(800),
        "did not bound the wait on an uncooperative gateway: {elapsed:?}"
    );
    assert_eq!(fake_model.requests().len(), 1, "must not start a new step");

    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    match (&tool_outputs.parts[0], &tool_outputs.parts[1]) {
        (
            Part::ToolOutput {
                call_id: a,
                result: a_result,
                ..
            },
            Part::ToolOutput {
                call_id: b,
                result: b_result,
                ..
            },
        ) => {
            assert_eq!(*a, fast_call.id);
            assert_eq!(a_result.status, ToolStatus::Ok);
            assert_eq!(*b, ignoring_call.id);
            assert_eq!(b_result.status, ToolStatus::Cancelled);
        }
        other => panic!("unexpected parts: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_a_blocked_first_call_keeps_completed_later_results() {
    let (blocked_call, blocked_part) = tool_call_part("blocked", json!({}));
    let (fast_a_call, fast_a_part) = tool_call_part("fast-a", json!({}));
    let (fast_b_call, fast_b_part) = tool_call_part("fast-b", json!({}));
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone {
            index: 0,
            part: blocked_part,
        }),
        Ok(ModelEvent::PartDone {
            index: 1,
            part: fast_a_part,
        }),
        Ok(ModelEvent::PartDone {
            index: 2,
            part: fast_b_part,
        }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::ToolUse,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);

    let gateway = FakeGateway::new(vec![], |call| {
        if call.name == "blocked" {
            std::thread::sleep(Duration::from_millis(900));
            ToolResult::text("blocked-done")
        } else {
            std::thread::sleep(Duration::from_millis(40));
            ToolResult::text(format!("{}-done", call.name))
        }
    });

    let cancel = CancellationToken::new();
    let cancel_in_background = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_in_background.cancel();
    });

    let input = turn_input(resolved(model_info(None)));
    let started = Instant::now();
    let (outcome, events) =
        run_within(Duration::from_secs(5), &engine, input, gateway, cancel).await;
    let elapsed = started.elapsed();

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    assert!(
        elapsed < Duration::from_millis(800),
        "did not stop after one shared cancellation grace window: {elapsed:?}"
    );
    assert_eq!(fake_model.requests().len(), 1, "must not start a new step");

    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    match (
        &tool_outputs.parts[0],
        &tool_outputs.parts[1],
        &tool_outputs.parts[2],
    ) {
        (
            Part::ToolOutput {
                call_id: blocked_id,
                result: blocked_result,
                ..
            },
            Part::ToolOutput {
                call_id: fast_a_id,
                result: fast_a_result,
                ..
            },
            Part::ToolOutput {
                call_id: fast_b_id,
                result: fast_b_result,
                ..
            },
        ) => {
            assert_eq!(*blocked_id, blocked_call.id);
            assert_eq!(blocked_result.status, ToolStatus::Cancelled);
            assert_eq!(*fast_a_id, fast_a_call.id);
            assert_eq!(fast_a_result.status, ToolStatus::Ok);
            assert_eq!(*fast_b_id, fast_b_call.id);
            assert_eq!(fast_b_result.status, ToolStatus::Ok);
        }
        other => panic!("unexpected parts: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_with_many_blocked_calls_uses_one_grace_window_and_aborts_leftovers() {
    let mut first_step = Vec::new();
    let mut expected_call_ids = Vec::new();
    for index in 0..8 {
        let (call, part) = tool_call_part(&format!("blocked-{index}"), json!({}));
        expected_call_ids.push(call.id);
        first_step.push(Ok(ModelEvent::PartDone { index, part }));
    }
    first_step.push(Ok(ModelEvent::Stop {
        reason: gakode_contracts::StopReason::ToolUse,
    }));

    let fake_model = FakeModel::new(vec![first_step]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);

    let blocking_gateway = BlockingGateway::new();
    let gateway: Arc<dyn ToolGateway> = blocking_gateway.clone();

    let cancel = CancellationToken::new();
    let cancel_in_background = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_in_background.cancel();
    });

    let input = turn_input(resolved(model_info(None)));
    let started = Instant::now();
    let (outcome, events) =
        run_within(Duration::from_secs(5), &engine, input, gateway, cancel).await;

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "cancel with many blocked calls took too long: {:?}",
        started.elapsed()
    );
    assert_eq!(fake_model.requests().len(), 1, "must not start a new step");

    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    assert_eq!(tool_outputs.parts.len(), 8);
    for (part, expected_id) in tool_outputs.parts.iter().zip(expected_call_ids.iter()) {
        match part {
            Part::ToolOutput {
                call_id, result, ..
            } => {
                assert_eq!(call_id, expected_id);
                assert_eq!(result.status, ToolStatus::Cancelled);
            }
            other => panic!("unexpected part: {other:?}"),
        }
    }

    tokio::time::timeout(Duration::from_secs(1), async {
        while blocking_gateway.active_calls() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("aborted blocked calls should clean up quickly");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_mid_stream_drops_uncommitted_text_without_a_dangling_tool_call() {
    let (_call, part) = tool_call_part("edit_file", json!({}));
    let model = ScriptedThenSilentModel::new(vec![
        Ok(ModelEvent::TextDelta {
            index: 0,
            text: "partial answer".into(),
        }),
        Ok(ModelEvent::PartDone { index: 1, part }),
    ]);
    let registry = FakeRegistry::new(model_info(None), Arc::new(model));
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("should never run"));

    let cancel = CancellationToken::new();
    let cancel_in_background = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_in_background.cancel();
    });

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) =
        run_within(Duration::from_secs(5), &engine, input, gateway, cancel).await;

    assert!(matches!(outcome, TurnOutcome::Cancelled));
    let committed: Vec<&TurnEvent> = events
        .iter()
        .filter(|e| matches!(e, TurnEvent::Committed { .. }))
        .collect();
    assert!(
        committed.is_empty(),
        "a cancelled step must never commit a half-streamed message, dangling tool call \
         included: {committed:?}"
    );
}

#[tokio::test]
async fn a_panic_in_the_gateway_gives_an_error_result_for_that_call_only() {
    let (ok_call, ok_part) = tool_call_part("ok", json!({}));
    let (bad_call, bad_part) = tool_call_part("panics", json!({}));
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone {
            index: 0,
            part: ok_part,
        }),
        Ok(ModelEvent::PartDone {
            index: 1,
            part: bad_part,
        }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::ToolUse,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |call| {
        if call.name == "panics" {
            panic!("boom");
        }
        ToolResult::text("fine")
    });

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(
        matches!(outcome, TurnOutcome::Failed { .. }),
        "the model stream ends without a stop event after the panicking step, which is a \
         distinct, already-covered failure; the important part is that run_tool_calls itself \
         did not panic"
    );
    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    let tool_outputs = &committed[1];
    match (&tool_outputs.parts[0], &tool_outputs.parts[1]) {
        (
            Part::ToolOutput {
                call_id: a,
                result: a_result,
                ..
            },
            Part::ToolOutput {
                call_id: b,
                result: b_result,
                ..
            },
        ) => {
            assert_eq!(*a, ok_call.id);
            assert_eq!(a_result.status, ToolStatus::Ok);
            assert_eq!(*b, bad_call.id);
            assert_eq!(b_result.status, ToolStatus::Error);
        }
        other => panic!("unexpected parts: {other:?}"),
    }
}

#[tokio::test]
async fn the_fourth_failure_ends_with_the_providers_message() {
    let steps = (1..=4)
        .map(|n| {
            vec![Err(ModelError {
                kind: ModelErrorKind::Overloaded,
                status: None,
                message: format!("overloaded-{n}"),
            })]
        })
        .collect();
    let fake_model = FakeModel::new(steps);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, _events) = run(&engine, input, gateway, CancellationToken::new()).await;

    match outcome {
        TurnOutcome::Failed { message } => assert_eq!(message, "overloaded-4"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(fake_model.requests().len(), 4);
}

#[tokio::test]
async fn non_retryable_errors_are_not_retried() {
    let fake_model = FakeModel::new(vec![vec![Err(ModelError {
        kind: ModelErrorKind::Auth,
        status: None,
        message: "invalid credentials".into(),
    })]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, _events) = run(&engine, input, gateway, CancellationToken::new()).await;

    match outcome {
        TurnOutcome::Failed { message } => assert_eq!(message, "invalid credentials"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(fake_model.requests().len(), 1, "Auth must not be retried");
}

#[tokio::test]
async fn context_too_long_right_after_tool_results_keeps_the_task_open_and_reports_usage() {
    let (_call, part) = tool_call_part("read_file", json!({}));
    let fake_model = FakeModel::new(vec![
        vec![
            Ok(ModelEvent::PartDone { index: 0, part }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::ToolUse,
            }),
        ],
        vec![Err(ModelError {
            kind: ModelErrorKind::ContextTooLong,
            status: None,
            message: "too long".into(),
        })],
        vec![
            Ok(ModelEvent::Usage {
                usage: Usage {
                    input: 10,
                    output: 2,
                    cache_read: 0,
                    cache_write: 0,
                },
            }),
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("the summary"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
        vec![
            Ok(ModelEvent::PartDone {
                index: 0,
                part: text_part("final answer"),
            }),
            Ok(ModelEvent::Stop {
                reason: gakode_contracts::StopReason::EndTurn,
            }),
        ],
    ]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("ok"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TurnEvent::StepStarted { step: 2 }))
            .count(),
        1,
        "compacting after ContextTooLong must retry the same step, not start a new one"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TurnEvent::Usage { .. }))
            .count(),
        1,
        "the compaction request's usage must be forwarded"
    );
    let requests = fake_model.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests[3].messages.len(),
        1,
        "history starts with the summary"
    );
    match &requests[3].messages[0].parts[0] {
        Part::Text { text } => assert_eq!(text, "the summary"),
        other => panic!("unexpected first message: {other:?}"),
    }
}

#[tokio::test]
async fn max_tokens_with_an_incomplete_tool_call_ends_with_a_notice() {
    let (_call, part) = tool_call_part("edit_file", json!({}));
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone {
            index: 0,
            part: text_part("let me look at that"),
        }),
        Ok(ModelEvent::PartDone { index: 1, part }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::MaxTokens,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("should never run"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert_eq!(
        fake_model.requests().len(),
        1,
        "must not loop into another step"
    );
    assert!(events.iter().any(|e| matches!(e, TurnEvent::Notice { .. })));
    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(committed.len(), 1);
    assert!(
        committed[0]
            .parts
            .iter()
            .all(|p| !matches!(p, Part::ToolCall { .. } | Part::ToolOutput { .. })),
        "the incomplete tool call must never be committed or run: {:?}",
        committed[0].parts
    );
}

#[tokio::test]
async fn refusal_ends_the_turn_with_a_notice() {
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone {
            index: 0,
            part: text_part("I can't help with that."),
        }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::Refusal,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert_eq!(fake_model.requests().len(), 1);
    assert!(events.iter().any(|e| matches!(e, TurnEvent::Notice { .. })));
    let committed: Vec<Message> = events
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::Committed { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(committed.len(), 1, "the partial text is still shown");
}

#[tokio::test]
async fn empty_answer_ends_the_turn_with_a_notice_and_commits_nothing() {
    let fake_model = FakeModel::new(vec![vec![Ok(ModelEvent::Stop {
        reason: gakode_contracts::StopReason::EndTurn,
    })]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));

    let input = turn_input(resolved(model_info(None)));
    let (outcome, events) = run(&engine, input, gateway, CancellationToken::new()).await;

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert_eq!(fake_model.requests().len(), 1, "must not loop");
    assert!(events.iter().any(|e| matches!(e, TurnEvent::Notice { .. })));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TurnEvent::Committed { .. })),
        "an empty answer is never committed"
    );
}

#[tokio::test]
async fn slow_events_receiver_does_not_block_the_turn() {
    let fake_model = FakeModel::new(vec![vec![
        Ok(ModelEvent::PartDone {
            index: 0,
            part: text_part("hello"),
        }),
        Ok(ModelEvent::Stop {
            reason: gakode_contracts::StopReason::EndTurn,
        }),
    ]]);
    let registry = FakeRegistry::new(model_info(None), fake_model.clone());
    let engine = NativeEngine::new(registry);
    let gateway = FakeGateway::new(vec![], |_| ToolResult::text("unused"));
    let input = turn_input(resolved(model_info(None)));

    // Capacity 1 and never drained: the second send (Committed) must not wait forever.
    let (tx, rx) = mpsc::channel(1);
    std::mem::forget(rx);

    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        engine.run_turn(input, gateway, tx, CancellationToken::new()),
    )
    .await
    .expect("run_turn did not finish against a slow receiver");

    assert!(matches!(outcome, TurnOutcome::Completed));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a slow receiver must not block the turn: {:?}",
        started.elapsed()
    );
}
