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

async fn pending_edit_confinement(count: usize, decision: Option<Decision>) -> Vec<bool> {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let projects = asking_projects();
    let gateway = Gateway::new(projects.clone());
    let chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let root_chat = ChatId::new();
    let mut pending = gateway.watch();
    let mut handles = Vec::new();
    for i in 0..count {
        let mut ctx = ctx(&settings, "lead");
        ctx.root_chat = root_chat.clone();
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "p".into(),
            name: "gakode__edit_file".into(),
            args: json!({"path": ctx.root.join(format!("src/file{i}.rs"))}),
        };
        let gw = gateway.clone();
        handles.push(tokio::spawn(async move {
            gw.call(&ctx, call, CancellationToken::new()).await
        }));
    }
    let timeout = Duration::from_secs(2);
    let id = tokio::time::timeout(timeout, pending.wait_for(|v| v.len() == count))
        .await
        .expect("edits did not reach approval")
        .unwrap()[0]
        .id
        .clone();
    chats.set_auto_edit(true);
    if let Some(decision) = decision {
        gateway.decide(&id, decision).await;
    } else {
        gateway.reevaluate(&root_chat);
        // No yield on the current-thread runtime until the flag is off again.
        chats.set_auto_edit(false);
    }
    for handle in handles {
        let result = tokio::time::timeout(timeout, handle)
            .await
            .expect("edit still pending")
            .unwrap();
        assert!(matches!(result.status, ToolStatus::Ok));
    }
    assert!(pending.borrow().is_empty());
    projects
        .requests()
        .into_iter()
        .filter_map(|req| match req {
            WorkerRequest::Tool { confine, .. } => Some(confine),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn pending_edit_stays_confined_when_auto_edit_turns_off_before_wakeup() {
    assert_eq!(pending_edit_confinement(1, None).await, [true]);
}

#[tokio::test]
async fn pending_edit_explicit_allow_is_unconfined_with_auto_edit_on() {
    assert_eq!(
        pending_edit_confinement(1, Some(Decision::Allow)).await,
        [false]
    );
}

#[tokio::test]
async fn pending_edit_remembered_allow_takes_precedence_over_auto_edit() {
    assert_eq!(
        pending_edit_confinement(2, Some(Decision::AllowAndRemember)).await,
        [false, false]
    );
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

#[tokio::test]
async fn allow_all_runs_what_would_ask_but_never_what_is_denied() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(
        json!({"approval": {
            "byDefault": "ask",
            "ask": {"gakode__shell_command": {}},
            "deny": {"gakode__git": {}},
        }}),
        agents,
    );
    let gateway = Gateway::new(asking_projects());
    let chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    chats.set_allow_all(true);
    let ctx = ctx(&settings, "lead");

    let timeout = Duration::from_secs(2);
    let run = tokio::time::timeout(
        timeout,
        gateway.call(&ctx, shell_call("ls"), CancellationToken::new()),
    )
    .await
    .expect("allow-all must not wait for an approval");
    assert!(matches!(run.status, ToolStatus::Ok));

    let mut denied = shell_call("git push");
    denied.name = "gakode__git".into();
    let denied = gateway.call(&ctx, denied, CancellationToken::new()).await;
    assert!(matches!(denied.status, ToolStatus::Denied));
}

#[tokio::test]
async fn allow_all_overrides_a_hook_that_asks_but_not_one_that_rejects() {
    for (reject, expected_ok) in [(None, true), (Some("no".to_string()), false)] {
        let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
        let settings = settings(json!({}), agents);
        let projects = FakeProjects::new(ready_empty(), move |req| match req {
            WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
                outcome: gakode_contracts::HookOutcome {
                    reject: reject.clone(),
                    ..outcome_with(gakode_core::config::ApprovalMode::Ask)
                },
            }),
            _ => Ok(WorkerResponse::Tool {
                result: gakode_contracts::ToolResult::text("ok"),
            }),
        });
        let gateway = Gateway::new(projects);
        let chats = FakeChats::new();
        let chats_dyn: Arc<dyn Chats> = chats.clone();
        gateway.set_chats(Arc::downgrade(&chats_dyn));
        chats.set_allow_all(true);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            gateway.call(
                &ctx(&settings, "lead"),
                shell_call("ls"),
                CancellationToken::new(),
            ),
        )
        .await
        .expect("allow-all must not wait for an approval");
        assert_eq!(matches!(result.status, ToolStatus::Ok), expected_ok);
    }
}

#[tokio::test]
async fn turning_allow_all_on_approves_pending_calls_and_leaves_questions_waiting() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({"approval": {"byDefault": "ask"}}), agents);
    let gateway = Gateway::new(asking_projects());
    let chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");
    let root_chat = ctx.root_chat.clone();
    let mut question = shell_call("");
    question.name = "gakode__ask_user".into();
    question.args = json!({"question": "Which?", "options": [{"label": "a"}], "multiple": true});

    let spawn = |call: ToolCall| {
        let (gateway, ctx) = (gateway.clone(), ctx.clone());
        tokio::spawn(async move { gateway.call(&ctx, call, CancellationToken::new()).await })
    };
    let shell = spawn(shell_call("ls"));
    let question = spawn(question);
    let timeout = Duration::from_secs(2);
    let mut pending = gateway.watch();
    tokio::time::timeout(timeout, pending.wait_for(|v| v.len() == 2))
        .await
        .expect("both calls wait")
        .unwrap();

    chats.set_allow_all(true);
    gateway.reevaluate(&root_chat);
    let result = tokio::time::timeout(timeout, shell)
        .await
        .expect("the pending approval is released")
        .unwrap();
    assert!(matches!(result.status, ToolStatus::Ok));
    let left = pending.borrow().clone();
    assert!(matches!(
        left.as_slice(),
        [gakode_contracts::AttentionItem {
            body: gakode_contracts::AttentionBody::Question { multiple: true, .. },
            ..
        }]
    ));
    gateway
        .decide(&left[0].id, Decision::Answer { text: "a".into() })
        .await;
    assert!(matches!(question.await.unwrap().status, ToolStatus::Ok));
}
