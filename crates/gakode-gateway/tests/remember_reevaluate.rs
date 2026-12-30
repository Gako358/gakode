mod common;

use common::*;
use gakode_contracts::testing::{FakeChats, FakeProjects};
use gakode_contracts::{
    AgentMode, Attention, Chats, Decision, ToolCall, ToolGateway, ToolStatus, WorkerRequest,
    WorkerResponse,
};
use gakode_core::{CallId, ChatId};
use gakode_gateway::Gateway;
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn shell_call(command: &str) -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: "p".into(),
        name: "gakode__shell_command".into(),
        args: json!({"command": command}),
    }
}

fn asking_projects() -> Arc<FakeProjects> {
    FakeProjects::new(ready_empty(), |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Preview { .. } => Ok(WorkerResponse::Preview { display: None }),
        WorkerRequest::Tool { .. } => Ok(WorkerResponse::Tool {
            result: gakode_contracts::ToolResult::text("ok"),
        }),
        _ => panic!("unexpected request"),
    })
}

#[tokio::test]
async fn remembering_a_shell_command_covers_only_the_exact_command() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let gateway = Gateway::new(asking_projects());
    let ctx1 = ctx(&settings, "lead");
    let root_chat = ctx1.root_chat.clone();

    let gw = gateway.clone();
    let handle = tokio::spawn(async move {
        gw.call(&ctx1, shell_call("ls"), CancellationToken::new())
            .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let id = gateway.watch().borrow().first().unwrap().id.clone();
    gateway.decide(&id, Decision::AllowAndRemember).await;
    let r = handle.await.unwrap();
    assert!(matches!(r.status, ToolStatus::Ok));

    let mut ctx2 = ctx(&settings, "lead");
    ctx2.root_chat = root_chat.clone();
    let r = gateway
        .call(&ctx2, shell_call("ls"), CancellationToken::new())
        .await;
    assert!(
        matches!(r.status, ToolStatus::Ok),
        "the exact remembered command must run without asking"
    );

    let mut ctx3 = ctx(&settings, "lead");
    ctx3.root_chat = root_chat;
    let cancel = CancellationToken::new();
    let gw3 = gateway.clone();
    let handle3 = tokio::spawn({
        let cancel = cancel.clone();
        async move { gw3.call(&ctx3, shell_call("pwd"), cancel).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        gateway.watch().borrow().len(),
        1,
        "a different command must still ask"
    );
    cancel.cancel();
    let _ = handle3.await;
}

#[tokio::test]
async fn reevaluate_approves_pending_edits_but_not_one_in_git() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let seen_confine = Arc::new(Mutex::new(Vec::new()));
    let seen = seen_confine.clone();
    let projects = FakeProjects::new(ready_empty(), move |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Preview { .. } => Ok(WorkerResponse::Preview { display: None }),
        WorkerRequest::Tool { confine, .. } => {
            seen.lock().unwrap().push(*confine);
            Ok(WorkerResponse::Tool {
                result: gakode_contracts::ToolResult::text("ok"),
            })
        }
        _ => panic!("unexpected request"),
    });
    let gateway = Gateway::new(projects);
    let fake_chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = fake_chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));

    let root = PathBuf::from("/tmp/gateway-reevaluate-test");
    let shared_chat = ChatId::new();

    let mut ok_ctx = ctx(&settings, "lead");
    ok_ctx.root = root.clone();
    ok_ctx.chat = shared_chat.clone();
    ok_ctx.root_chat = shared_chat.clone();
    let ok_call = ToolCall {
        id: CallId::new(),
        provider_id: "p".into(),
        name: "gakode__edit_file".into(),
        args: json!({"path": root.join("src/lib.rs").to_string_lossy()}),
    };

    let mut git_ctx = ctx(&settings, "lead");
    git_ctx.root = root.clone();
    git_ctx.chat = shared_chat.clone();
    git_ctx.root_chat = shared_chat.clone();
    let git_call = ToolCall {
        id: CallId::new(),
        provider_id: "p".into(),
        name: "gakode__edit_file".into(),
        args: json!({"path": root.join(".git/config").to_string_lossy()}),
    };

    let gw1 = gateway.clone();
    let handle1 =
        tokio::spawn(async move { gw1.call(&ok_ctx, ok_call, CancellationToken::new()).await });
    let gw2 = gateway.clone();
    let cancel2 = CancellationToken::new();
    let handle2 = tokio::spawn({
        let cancel2 = cancel2.clone();
        async move { gw2.call(&git_ctx, git_call, cancel2).await }
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(gateway.watch().borrow().len(), 2);

    fake_chats.set_auto_edit(true);
    gateway.reevaluate(&shared_chat);

    let r1 = tokio::time::timeout(Duration::from_millis(200), handle1)
        .await
        .expect("the edit outside .git must be approved")
        .unwrap();
    assert!(matches!(r1.status, ToolStatus::Ok));
    assert_eq!(*seen_confine.lock().unwrap(), vec![true]);

    assert_eq!(
        gateway.watch().borrow().len(),
        1,
        "the .git edit must still be waiting"
    );
    cancel2.cancel();
    let _ = handle2.await;
}
