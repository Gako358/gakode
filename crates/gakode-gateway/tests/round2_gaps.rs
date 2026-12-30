mod common;

use common::*;
use gakode_contracts::testing::FakeProjects;
use gakode_contracts::{
    AgentMode, Attention, AttentionBody, Chats, Decision, HookOutcome, ServiceError, ToolCall,
    ToolDisplay, ToolGateway, ToolResult, ToolStatus, WorkerRequest, WorkerResponse,
};
use gakode_core::{CallId, ChatId};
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

#[tokio::test]
async fn invalid_json_arguments_answer_error_without_running_anything() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), |_| {
        panic!("invalid arguments must never reach the worker")
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call("gakode__shell_command", json!({"_invalid": "not json"})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Error));
    assert!(result_text(&r).contains("not json"));
}

#[tokio::test]
async fn hook_notices_and_system_messages_are_both_shown_via_notice() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: HookOutcome {
                notices: vec!["a notice".into()],
                system_messages: vec!["a system message".into()],
                ..Default::default()
            },
        }),
        WorkerRequest::Tool { .. } => Ok(WorkerResponse::Tool {
            result: ToolResult::text("ok"),
        }),
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let chats = RecordingChats::new();
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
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

    let texts: Vec<String> = chats.notices().into_iter().map(|(_, t)| t).collect();
    assert!(
        texts.contains(&"a notice".to_string()),
        "notices: {texts:?}"
    );
    assert!(
        texts.contains(&"a system message".to_string()),
        "notices: {texts:?}"
    );
    // The hook ran twice (preToolCall and postToolCall), so each message was shown twice.
    assert_eq!(texts.len(), 4, "notices: {texts:?}");
}

#[tokio::test]
async fn spawn_agent_denied_keeps_denied_status_with_the_allowed_models() {
    let agents = vec![
        agent("lead", AgentMode::Primary, &[], &[]),
        agent("worker", AgentMode::Subagent, &[], &["lead"]),
    ];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), echo_handler());
    let gateway = Gateway::new(projects);
    let chats = RecordingChats::new();
    chats.set_subagent(Err(ServiceError::Denied {
        message: "allowed models: anthropic/claude-opus-5-6".into(),
    }));
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call(
                "gakode__spawn_agent",
                json!({"agent": "worker", "task": "do it", "model": "github-copilot/gpt"}),
            ),
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(r.status, ToolStatus::Denied),
        "status was {:?}",
        r.status
    );
    assert!(result_text(&r).contains("allowed models"));
}

#[tokio::test]
async fn malformed_explicit_spawn_model_is_rejected_before_chat_service() {
    let agents = vec![
        agent("lead", AgentMode::Primary, &[], &[]),
        agent("worker", AgentMode::Subagent, &[], &["lead"]),
    ];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), echo_handler());
    let gateway = Gateway::new(projects);
    let chats = RecordingChats::new();
    chats.set_subagent(Ok(gakode_contracts::SubagentReport {
        chat: ChatId::new(),
        text: "should not run".into(),
        status: ToolStatus::Ok,
    }));
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call(
                "gakode__spawn_agent",
                json!({"agent": "worker", "task": "do it", "model": "malformed"}),
            ),
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(r.status, ToolStatus::Error));
    assert!(result_text(&r).contains("invalid model reference"));
    assert_eq!(chats.subagent_calls(), 0, "chat service must not be called");
}

#[tokio::test]
async fn spawn_agent_without_explicit_model_preserves_default_resolution() {
    let agents = vec![
        agent("lead", AgentMode::Primary, &[], &[]),
        agent("worker", AgentMode::Subagent, &[], &["lead"]),
    ];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), echo_handler());
    let gateway = Gateway::new(projects);
    let chats = RecordingChats::new();
    chats.set_subagent(Ok(gakode_contracts::SubagentReport {
        chat: ChatId::new(),
        text: "ok".into(),
        status: ToolStatus::Ok,
    }));
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call(
                "gakode__spawn_agent",
                json!({"agent": "worker", "task": "do it"}),
            ),
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(r.status, ToolStatus::Ok));
    assert_eq!(chats.subagent_calls(), 1);
    assert_eq!(chats.last_spawn().and_then(|spawn| spawn.model), None);
}

#[tokio::test]
async fn post_tool_call_hook_runs_after_a_daemon_side_tool() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), echo_handler());
    let gateway = Gateway::new(projects.clone());
    let ctx = ctx(&settings, "lead");

    let r = gateway
        .call(
            &ctx,
            call("gakode__skill", json!({"name": "missing"})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Error));

    let post_hooks = projects
        .requests()
        .into_iter()
        .filter(|r| {
            matches!(
                r,
                WorkerRequest::Hooks {
                    kind: gakode_core::config::HookKind::PostToolCall,
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        post_hooks, 1,
        "postToolCall must run once for the daemon-side skill tool"
    );
}

#[tokio::test]
async fn allow_and_remember_reevaluates_other_pending_items_of_the_same_root_chat() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Tool { .. } => Ok(WorkerResponse::Tool {
            result: ToolResult::text("ok"),
        }),
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let chats = RecordingChats::new();
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let shared_chat = ChatId::new();
    let mut ctx1 = ctx(&settings, "lead");
    ctx1.chat = shared_chat.clone();
    ctx1.root_chat = shared_chat.clone();
    let mut ctx2 = ctx(&settings, "lead");
    ctx2.chat = shared_chat.clone();
    ctx2.root_chat = shared_chat.clone();

    let gw1 = gateway.clone();
    let handle1 = tokio::spawn(async move {
        gw1.call(
            &ctx1,
            call("gakode__shell_command", json!({"command": "ls"})),
            CancellationToken::new(),
        )
        .await
    });
    let gw2 = gateway.clone();
    let handle2 = tokio::spawn(async move {
        gw2.call(
            &ctx2,
            call("gakode__shell_command", json!({"command": "ls"})),
            CancellationToken::new(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let pending = gateway.watch().borrow().clone();
    assert_eq!(
        pending.len(),
        2,
        "both identical pending shell commands must be waiting"
    );

    let first_id = pending[0].id.clone();
    let outcome = gateway.decide(&first_id, Decision::AllowAndRemember).await;
    assert!(matches!(outcome, gakode_contracts::DecideOutcome::Applied));

    let r1 = tokio::time::timeout(Duration::from_millis(200), handle1)
        .await
        .unwrap()
        .unwrap();
    let r2 = tokio::time::timeout(Duration::from_millis(200), handle2)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(r1.status, ToolStatus::Ok));
    assert!(
        matches!(r2.status, ToolStatus::Ok),
        "the other pending identical command must be approved by reevaluate, not left waiting"
    );
    assert!(gateway.watch().borrow().is_empty());
}

#[tokio::test]
async fn preview_is_filled_for_an_edit_file_approval() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Preview { .. } => Ok(WorkerResponse::Preview {
            display: Some(ToolDisplay::Diff {
                path: "src/lib.rs".into(),
                unified: "@@ -1 +1 @@".into(),
            }),
        }),
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let ctx = ctx(&settings, "lead");
    let cancel = CancellationToken::new();
    let gw = gateway.clone();
    let path = ctx.root.join("src/lib.rs");
    let handle = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            gw.call(
                &ctx,
                call("gakode__edit_file", json!({"path": path.to_string_lossy(), "original_content": "a", "new_content": "b"})),
                cancel,
            )
            .await
        }
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let pending = gateway.watch().borrow().clone();
    assert_eq!(pending.len(), 1);
    match &pending[0].body {
        AttentionBody::Approval { preview, .. } => {
            assert_eq!(
                preview.as_ref(),
                Some(&ToolDisplay::Diff {
                    path: "src/lib.rs".into(),
                    unified: "@@ -1 +1 @@".into()
                })
            );
        }
        other => panic!("expected an approval body, got {other:?}"),
    }
    cancel.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn cancelling_a_parent_token_resolves_every_pending_request_under_it() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let projects = FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        _ => panic!("the calls must stay pending, not run"),
    });
    let gateway = Gateway::new(projects);
    let ctx1 = ctx(&settings, "lead");
    let ctx2 = ctx(&settings, "lead");
    let parent = CancellationToken::new();
    let child1 = parent.child_token();
    let child2 = parent.child_token();

    let gw1 = gateway.clone();
    let handle1 =
        tokio::spawn(async move { gw1.call(&ctx1, call("other__one", json!({})), child1).await });
    let gw2 = gateway.clone();
    let handle2 =
        tokio::spawn(async move { gw2.call(&ctx2, call("other__two", json!({})), child2).await });

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(gateway.watch().borrow().len(), 2);

    parent.cancel();

    let r1 = tokio::time::timeout(Duration::from_millis(200), handle1)
        .await
        .unwrap()
        .unwrap();
    let r2 = tokio::time::timeout(Duration::from_millis(200), handle2)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(r1.status, ToolStatus::Cancelled));
    assert!(matches!(r2.status, ToolStatus::Cancelled));
    assert!(gateway.watch().borrow().is_empty());
}
