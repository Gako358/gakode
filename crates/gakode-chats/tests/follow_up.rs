mod common;

use std::time::Duration;

use gakode_chats::ChatService;
use gakode_contracts::*;

#[tokio::test]
async fn follow_up_runs_exactly_once() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("follow-up");

    // A hook that always asks for a follow-up: if gakode-chats chained it past one
    // level, the third turn would exhaust this two-step engine.
    let turns = vec![
        common::completed_step("first"),
        common::completed_step("second"),
    ];
    let deps = common::make_deps_with_hook(settings.clone(), &project, turns, Vec::new(), |_req| {
        Ok(WorkerResponse::Hooks {
            outcome: HookOutcome {
                approval: None,
                reject: None,
                follow_up: Some("keep going".into()),
                system_messages: Vec::new(),
                additional_context: Vec::new(),
                notices: Vec::new(),
            },
        })
    });
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    let (_, mut rx) = svc.subscribe(&chat, 100).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");

    let mut finished = 0;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(3), rx.recv()).await {
            Ok(Ok(ChatPush::Record { record }))
                if matches!(record.body, LogBody::TurnFinished { .. }) =>
            {
                finished += 1;
                if finished == 2 {
                    break;
                }
            }
            Ok(Ok(_)) => {}
            _ => break,
        }
    }
    assert_eq!(
        finished, 2,
        "the original turn and exactly one follow-up turn should finish"
    );

    tokio::time::sleep(Duration::from_millis(100)).await;

    let history = svc.history(&chat, u64::MAX, 1000).await.expect("history");
    let turn_starts = history
        .iter()
        .filter(|r| matches!(r.body, LogBody::TurnStarted { .. }))
        .count();
    assert_eq!(
        turn_starts, 2,
        "a follow-up produced by a follow-up turn must be ignored"
    );

    let summaries = svc.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present");
    assert_eq!(summary.queued, 0);
    assert!(matches!(summary.state, ChatState::Idle));
}
