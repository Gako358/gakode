mod common;

use gakode_chats::ChatService;
use gakode_contracts::testing::*;
use gakode_contracts::*;
use serde_json::json;

#[tokio::test]
async fn profile_switch_across_engines_is_refused() {
    let agents = vec![common::lead_agent()];
    let config = json!({
        "defaultAgent": "lead",
        "defaultProfile": "native-profile",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": {
            "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null },
            "claude": { "kind": "claude-code", "program": "claude" },
        },
        "profiles": {
            "native-profile": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] },
            "claude-profile": { "default": { "model": "claude/model-b", "variant": null }, "agents": {}, "extraModels": [] },
        },
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("profile-switch");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("native-profile".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    let result = svc
        .update(
            &chat,
            ChatChange::Profile {
                profile: "claude-profile".into(),
            },
        )
        .await;
    assert!(
        matches!(result, Err(ServiceError::EngineChange)),
        "switching to a different engine must be refused, got {result:?}"
    );

    let summaries = svc.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present");
    assert_eq!(
        summary.profile, "native-profile",
        "the refused switch must not change the stored profile"
    );
}
