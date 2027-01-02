mod common;

use std::sync::Arc;

use gakode_chats::ChatService;
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{ChatId, ProjectId};
use tokio_util::sync::CancellationToken;

fn root_ctx(
    settings: Arc<Settings>,
    parent_chat: ChatId,
    root_chat: ChatId,
    project: ProjectId,
) -> ToolCtx {
    let mut ctx = test_ctx(settings, "lead");
    ctx.project = project;
    ctx.chat = parent_chat;
    ctx.root_chat = root_chat;
    ctx.profile = "test".into();
    ctx
}

#[tokio::test]
async fn two_parallel_subagents_both_complete() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("subagents-parallel");

    let turns = vec![
        common::completed_step("agent one done"),
        common::completed_step("agent two done"),
    ];
    let deps = common::make_deps(settings.clone(), &project, turns, Vec::new());
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let root_id = svc.create(new).await.expect("create root chat");

    let cur = settings.current();
    let ctx = root_ctx(cur, root_id.clone(), root_id.clone(), project.id.clone());

    let svc_a = svc.clone();
    let ctx_a = ctx.clone();
    let fut_a = tokio::spawn(async move {
        svc_a
            .run_subagent(
                &ctx_a,
                SpawnAgent {
                    agent: "helper".into(),
                    task: "task one".into(),
                    activity: None,
                    chat_id: None,
                    model: None,
                    variant: None,
                    call: None,
                },
                CancellationToken::new(),
            )
            .await
    });
    let svc_b = svc.clone();
    let ctx_b = ctx.clone();
    let fut_b = tokio::spawn(async move {
        svc_b
            .run_subagent(
                &ctx_b,
                SpawnAgent {
                    agent: "helper".into(),
                    task: "task two".into(),
                    activity: None,
                    chat_id: None,
                    model: None,
                    variant: None,
                    call: None,
                },
                CancellationToken::new(),
            )
            .await
    });

    let report_a = fut_a.await.unwrap().expect("sub-agent one completes");
    let report_b = fut_b.await.unwrap().expect("sub-agent two completes");

    assert_eq!(report_a.status, ToolStatus::Ok);
    assert_eq!(report_b.status, ToolStatus::Ok);
    assert_ne!(report_a.chat, report_b.chat);
    assert!(report_a.text == "agent one done" || report_a.text == "agent two done");
    assert!(report_b.text == "agent one done" || report_b.text == "agent two done");
}

#[tokio::test]
async fn resumed_subagent_continues_same_chat() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("subagents-resume");

    let turns = vec![
        common::completed_step("first answer"),
        common::completed_step("second answer"),
    ];
    let deps = common::make_deps(settings.clone(), &project, turns, Vec::new());
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let root_id = svc.create(new).await.expect("create root chat");
    let cur = settings.current();
    let ctx = root_ctx(cur, root_id.clone(), root_id.clone(), project.id.clone());

    let first = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "first task".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("first run");
    assert_eq!(first.text, "first answer");

    let second = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "second task".into(),
                activity: None,
                chat_id: Some(first.chat.clone()),
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("resumed run");

    assert_eq!(second.chat, first.chat);
    assert_eq!(second.text, "second answer");

    let history = svc
        .history(&first.chat, u64::MAX, 100)
        .await
        .expect("history");
    let user_messages: Vec<_> = history
        .iter()
        .filter_map(|r| match &r.body {
            LogBody::Message { message, .. } if matches!(message.role, Role::User) => {
                message.parts.first()
            }
            _ => None,
        })
        .collect();
    assert!(
        user_messages.len() >= 2,
        "both tasks should be logged on the resumed chat"
    );
}
