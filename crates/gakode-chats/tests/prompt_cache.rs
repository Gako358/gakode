mod common;

use std::time::Duration;

use gakode_chats::ChatService;
use gakode_contracts::testing::*;
use gakode_contracts::*;

#[tokio::test]
async fn prompt_is_frozen_across_ten_turns() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("prompt-cache");

    let turns: Vec<EngineStep> = (0..10)
        .map(|i| common::completed_step(&format!("reply {i}")))
        .collect();
    let deps = common::make_deps(settings.clone(), &project, turns, Vec::new());
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    for i in 0..10 {
        svc.send(
            &chat,
            vec![Part::Text {
                text: format!("message {i}"),
            }],
        )
        .await
        .expect("send");
        loop {
            match tokio::time::timeout(Duration::from_secs(3), rx.recv()).await {
                Ok(Ok(ChatPush::Record { record }))
                    if matches!(record.body, LogBody::TurnFinished { .. }) =>
                {
                    break;
                }
                Ok(Ok(_)) => continue,
                other => panic!("turn {i} did not finish in time: {other:?}"),
            }
        }
    }

    let history = svc.history(&chat, u64::MAX, 1000).await.expect("history");
    let prompt_records = history
        .iter()
        .filter(|r| matches!(r.body, LogBody::Prompt { .. }))
        .count();
    assert_eq!(
        prompt_records, 1,
        "the system prompt and tool list must be built once and reused across turns"
    );

    let turn_starts = history
        .iter()
        .filter(|r| matches!(r.body, LogBody::TurnStarted { .. }))
        .count();
    assert_eq!(turn_starts, 10);
}
