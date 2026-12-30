mod common;

use common::*;
use gakode_contracts::testing::{FakeChats, FakeProjects};
use gakode_contracts::{
    AgentMode, Attention, Chats, DecideOutcome, Decision, HookOutcome, ToolCall, ToolGateway,
    ToolResult, ToolStatus, WorkerRequest, WorkerResponse,
};
use gakode_core::CallId;
use gakode_core::config::ApprovalMode;
use gakode_gateway::Gateway;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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

#[tokio::test]
async fn step1_disabled_tool_is_denied_without_reaching_the_worker() {
    let agents = vec![agent("lead", AgentMode::Primary, &["read_file"], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), |_| {
        panic!("a disabled tool must never reach the worker")
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call("gakode__read_file", json!({})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Denied));
}

#[tokio::test]
async fn step2_deny_rule_wins_over_a_hooks_allow() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(
        json!({"approval": {"deny": {"gakode__shell_command": {}}}}),
        agents,
    );
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let counted = hook_calls.clone();
    let projects = FakeProjects::new(ready_empty(), move |req| match req {
        WorkerRequest::Hooks { .. } => {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(WorkerResponse::Hooks {
                outcome: outcome_with(ApprovalMode::Allow),
            })
        }
        _ => panic!("a denied call must never run"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call("gakode__shell_command", json!({"command": "ls"})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Denied));
    assert_eq!(
        hook_calls.load(Ordering::SeqCst),
        0,
        "a deny rule must short-circuit before any hook runs"
    );
}

#[tokio::test]
async fn step3_a_rejecting_hook_denies_the_call() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: HookOutcome {
                reject: Some("blocked by hook".into()),
                ..empty_outcome()
            },
        }),
        _ => panic!("a rejected call must never run"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call("gakode__shell_command", json!({"command": "rm -rf /"})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Denied));
}

#[tokio::test]
async fn step4_a_hooks_ask_creates_a_pending_approval() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: outcome_with(ApprovalMode::Ask),
        }),
        WorkerRequest::Tool { .. } => Ok(WorkerResponse::Tool {
            result: ToolResult::text("ok"),
        }),
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let cancel = CancellationToken::new();
    let gw = gateway.clone();
    let handle = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            gw.call(
                &ctx,
                call("gakode__shell_command", json!({"command": "ls"})),
                cancel,
            )
            .await
        }
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let items = gateway.watch().borrow().clone();
    assert_eq!(items.len(), 1);
    let id = items[0].id.clone();
    let outcome = gateway.decide(&id, Decision::Allow).await;
    assert!(matches!(outcome, DecideOutcome::Applied));

    let r = handle.await.unwrap();
    assert!(matches!(r.status, ToolStatus::Ok));
}

#[tokio::test]
async fn step8_a_default_allow_tool_runs_confined_inside_the_root() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let seen_confine = Arc::new(Mutex::new(None));
    let seen = seen_confine.clone();
    let projects = FakeProjects::new(ready_empty(), move |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Tool { confine, .. } => {
            *seen.lock().unwrap() = Some(*confine);
            Ok(WorkerResponse::Tool {
                result: ToolResult::text("ok"),
            })
        }
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");
    let path = ctx.root.join("src/lib.rs");

    let r = gateway
        .call(
            &ctx,
            call("gakode__read_file", json!({"path": path.to_string_lossy()})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Ok));
    assert_eq!(*seen_confine.lock().unwrap(), Some(true));
}

#[tokio::test]
async fn step8_a_default_allow_tool_asks_when_the_path_is_outside_the_root() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        _ => panic!("the call must wait for approval, not run"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let cancel = CancellationToken::new();
    let gw = gateway.clone();
    let handle = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            gw.call(
                &ctx,
                call("gakode__read_file", json!({"path": "/etc/passwd"})),
                cancel,
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(gateway.watch().borrow().len(), 1);
    cancel.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn auto_edit_runs_edit_tools_confined_when_the_path_is_inside_the_root() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let seen_confine = Arc::new(Mutex::new(None));
    let seen = seen_confine.clone();
    let projects = FakeProjects::new(ready_empty(), move |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Tool { confine, .. } => {
            *seen.lock().unwrap() = Some(*confine);
            Ok(WorkerResponse::Tool {
                result: ToolResult::text("ok"),
            })
        }
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let fake_chats = FakeChats::new();
    fake_chats.set_auto_edit(true);
    let chats_dyn: Arc<dyn Chats> = fake_chats;
    gateway.set_chats(Arc::downgrade(&chats_dyn));

    let ctx = ctx(&settings, "lead");
    let path = ctx.root.join("src/lib.rs");
    let call = call(
        "gakode__edit_file",
        json!({
            "path": path.to_string_lossy(),
            "original_content": "a",
            "new_content": "b"
        }),
    );
    let r = gateway.call(&ctx, call, CancellationToken::new()).await;

    assert!(matches!(r.status, ToolStatus::Ok));
    assert_eq!(*seen_confine.lock().unwrap(), Some(true));
    assert_eq!(gateway.watch().borrow().len(), 0);
}

#[tokio::test]
async fn step9_by_default_deny_denies_an_unmatched_tool() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "deny"}}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        _ => panic!("a byDefault deny must never run"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call("other__thing", json!({})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Denied));
}
