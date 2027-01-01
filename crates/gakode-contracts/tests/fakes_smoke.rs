use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use gakode_contracts::testing::{
    EngineStep, FakeAttention, FakeChats, FakeEngine, FakeGateway, FakeModel, FakeProjects,
    FakeRegistry, FakeTerminals, MemoryStore, chat_summary, project_summary, test_ctx,
    test_settings,
};
use gakode_contracts::{
    Attention, AttentionBody, AttentionItem, ChatPush, ChatState, ChatStore, Chats, Decision,
    LiveEvent, LogBody, ModelClient, ModelError, ModelEvent, ModelInfo, ModelRegistry,
    ModelRequest, OpenMode, ProjectState, Projects, QuestionOption, ServiceError, StopReason,
    Terminals, ToolCall, ToolGateway, ToolResult, ToolSpec, ToolStatus, TurnEngine, TurnEvent,
    TurnInput, TurnOutcome, WorkerReady, WorkerRequest, WorkerResponse,
};
use gakode_core::config::ModelRef;
use gakode_core::{AttentionId, CallId, ChatId, InputEvent};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

async fn drain<T>(mut stream: Pin<Box<dyn Stream<Item = T> + Send>>) -> Vec<T> {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut out = Vec::new();
    while let Poll::Ready(Some(item)) = stream.as_mut().poll_next(&mut cx) {
        out.push(item);
    }
    out
}

fn request() -> ModelRequest {
    ModelRequest {
        model: "test-model".into(),
        system: "system".into(),
        messages: Vec::new(),
        tools: Vec::new().into(),
        max_output_tokens: 100,
        effort: None,
        extra: Default::default(),
        cache_key: "c-1".into(),
        initiator: gakode_contracts::Initiator::User,
    }
}

#[tokio::test]
async fn fake_model_and_registry() {
    let model = FakeModel::new(vec![vec![Ok(ModelEvent::Stop {
        reason: StopReason::EndTurn,
    })]]);
    let stream = model
        .stream(request(), CancellationToken::new())
        .await
        .expect("stream");
    let events = drain(stream).await;
    assert_eq!(events.len(), 1);
    assert_eq!(model.requests().len(), 1);

    let info = ModelInfo {
        model: ModelRef {
            provider: "default".into(),
            model: "test-model".into(),
        },
        engine: gakode_contracts::EngineKind::Native,
        context_tokens: None,
        max_output_tokens: 100,
        price: None,
        images: false,
    };
    let registry = FakeRegistry::new(info.clone(), model.clone());
    let got = registry.info(&info.model).await.unwrap();
    assert_eq!(got, info);
    let _: std::sync::Arc<dyn ModelClient> = registry.client(&info.model).await.unwrap();
}

#[tokio::test]
async fn fake_gateway_and_engine() {
    let spec = ToolSpec {
        name: "gakode__noop".into(),
        description: "noop".into(),
        input_schema: json!({}),
    };
    let gateway = FakeGateway::new(vec![spec], |_call| ToolResult::text("done"));
    let settings = test_settings(json!({}), Vec::new());
    let ctx = test_ctx(settings.current(), "lead");
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "call_1".into(),
        name: "gakode__noop".into(),
        args: json!({}),
    };
    let result = gateway
        .call(&ctx, call.clone(), CancellationToken::new())
        .await;
    assert_eq!(result.status, ToolStatus::Ok);
    assert_eq!(gateway.calls(), vec![call.clone()]);

    let engine = FakeEngine::new(vec![EngineStep {
        calls: vec![call],
        events: vec![TurnEvent::Notice { text: "hi".into() }],
        outcome: TurnOutcome::Completed,
    }]);
    let turn_input = TurnInput {
        ctx,
        system: "system".into(),
        tools: Vec::new().into(),
        history: Vec::new(),
        model: gakode_contracts::ResolvedModel {
            info: ModelInfo {
                model: ModelRef {
                    provider: "default".into(),
                    model: "test-model".into(),
                },
                engine: gakode_contracts::EngineKind::Native,
                context_tokens: None,
                max_output_tokens: 100,
                price: None,
                images: false,
            },
            variant: None,
            effort: None,
            extra: Default::default(),
        },
        initiator: gakode_contracts::Initiator::User,
        engine_state: None,
    };
    let (tx, mut rx) = mpsc::channel(8);
    let outcome = engine
        .run_turn(turn_input, gateway.clone(), tx, CancellationToken::new())
        .await;
    assert_eq!(outcome, TurnOutcome::Completed);
    assert_eq!(gateway.calls().len(), 2);
    assert!(rx.recv().await.is_some());
    assert_eq!(engine.inputs().len(), 1);
}

#[tokio::test]
async fn fake_projects_and_attention() {
    let ready = WorkerReady {
        protocol: gakode_contracts::PROTOCOL,
        tools: Vec::new(),
        mcp: Vec::new(),
        agents_md: Vec::new(),
    };
    let projects = FakeProjects::new(ready, |_req| Ok(WorkerResponse::Done));
    let id = projects
        .open(PathBuf::from("/tmp/demo"), OpenMode::Default)
        .await
        .unwrap();
    let response = projects
        .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(response, WorkerResponse::Done);
    assert_eq!(projects.requests().len(), 1);
    projects.set_projects(vec![project_summary("demo", ProjectState::Ready)]);

    let attention = FakeAttention::new();
    let item = AttentionItem {
        id: AttentionId::new(),
        project: id.clone(),
        chat: ChatId::new(),
        root_chat: ChatId::new(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 0,
        body: AttentionBody::Question {
            question: "ok?".into(),
            options: vec![QuestionOption {
                label: "yes".into(),
                description: None,
            }],
            allow_freeform: false,
            multiple: false,
        },
    };
    attention.set(vec![item.clone()]);
    let outcome = attention.decide(&item.id, Decision::Allow).await;
    assert_eq!(outcome, gakode_contracts::DecideOutcome::Applied);
    assert_eq!(attention.decisions(), vec![(item.id, Decision::Allow)]);
}

#[tokio::test]
async fn fake_chats_and_terminals() {
    let chats = FakeChats::new();
    chats.set_chats(vec![chat_summary("c-1", ChatState::Idle)]);
    chats.set_auto_edit(true);
    let chat = ChatId::from("c-1");
    assert!(chats.auto_edit(&chat));
    let (snapshot, mut rx) = chats.subscribe(&chat, 10).await.unwrap();
    assert_eq!(snapshot.summary.id, chat);
    chats.publish(&chat, LiveEvent::StepReset);
    let push = rx.recv().await.unwrap();
    assert!(matches!(
        push,
        ChatPush::Live {
            event: LiveEvent::StepReset
        }
    ));

    let terminals = FakeTerminals::new();
    let term = terminals
        .open(
            gakode_contracts::TermOpen {
                project: None,
                cwd: PathBuf::from("/tmp"),
                kind: gakode_contracts::TermKind::Shell,
                title: None,
                cols: 80,
                rows: 24,
            },
            Default::default(),
        )
        .await
        .unwrap();
    terminals
        .input(&term, InputEvent::Focus { gained: true })
        .await
        .unwrap();
    assert_eq!(terminals.inputs(), vec![InputEvent::Focus { gained: true }]);
}

#[tokio::test]
async fn memory_store_roundtrip() {
    let store = MemoryStore::new();
    let chat = ChatId::new();
    let record = store
        .create(&chat, LogBody::Notice { text: "hi".into() })
        .unwrap();
    assert_eq!(record.seq, 0);
    let sha = store.put_blob(&chat, b"hello").unwrap();
    assert_eq!(store.get_blob(&chat, &sha).unwrap(), b"hello");
    assert_eq!(store.read(&chat).unwrap().len(), 1);
    assert_eq!(store.list().unwrap(), vec![chat.clone()]);
    store.delete(&chat).unwrap();
    assert!(store.list().unwrap().is_empty());
}

#[allow(dead_code)]
fn unused_error_variants_are_constructible() -> Result<(), ModelError> {
    let _: Result<(), ServiceError> = Err(ServiceError::NotFound);
    Ok(())
}
