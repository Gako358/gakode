mod common;

use common::*;
use gakode_contracts::testing::{FakeChats, FakeProjects};
use gakode_contracts::{
    AgentMode, Attention, Chats, DecideOutcome, Decision, ToolCall, ToolGateway, ToolStatus,
    WorkerRequest, WorkerResponse,
};
use gakode_core::CallId;
use gakode_gateway::Gateway;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn call(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: "p".into(),
        name: name.into(),
        args,
    }
}

fn asking_projects() -> Arc<FakeProjects> {
    FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Tool { .. } => Ok(WorkerResponse::Tool {
            result: gakode_contracts::ToolResult::text("ok"),
        }),
        _ => panic!("unexpected request"),
    })
}

#[tokio::test]
async fn two_decisions_at_once_give_one_effect() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let gateway = Gateway::new(asking_projects());
    let ctx = ctx(&settings, "lead");

    let gw = gateway.clone();
    let handle = tokio::spawn(async move {
        gw.call(
            &ctx,
            call("other__thing", json!({})),
            CancellationToken::new(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;

    let id = gateway
        .watch()
        .borrow()
        .first()
        .expect("a pending approval")
        .id
        .clone();
    let id2 = id.clone();
    let g1 = gateway.clone();
    let g2 = gateway.clone();
    let (o1, o2) = tokio::join!(
        g1.decide(&id, Decision::Allow),
        g2.decide(&id2, Decision::Deny { reason: None })
    );
    let applied = [&o1, &o2]
        .iter()
        .filter(|o| matches!(o, DecideOutcome::Applied))
        .count();
    let already = [&o1, &o2]
        .iter()
        .filter(|o| matches!(o, DecideOutcome::AlreadyResolved))
        .count();
    assert_eq!(applied, 1, "exactly one decide() call must win the race");
    assert_eq!(
        already, 1,
        "the other decide() call must see AlreadyResolved"
    );

    let _ = handle.await;
    assert!(gateway.watch().borrow().is_empty());
}

#[tokio::test]
async fn cancel_resolves_the_pending_request() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let fake_chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = fake_chats.clone();
    let gateway = Gateway::new(asking_projects());
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");

    let cancel = CancellationToken::new();
    let gw = gateway.clone();
    let handle = tokio::spawn({
        let cancel = cancel.clone();
        async move { gw.call(&ctx, call("other__thing", json!({})), cancel).await }
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(gateway.watch().borrow().len(), 1);
    cancel.cancel();

    let result = handle.await.unwrap();
    assert!(matches!(result.status, ToolStatus::Cancelled));
    assert!(
        gateway.watch().borrow().is_empty(),
        "cancelling must resolve the pending request"
    );
}
