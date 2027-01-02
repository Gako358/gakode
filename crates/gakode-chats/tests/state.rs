mod common;

use std::sync::Arc;
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{AttentionId, CallId};
use serde_json::json;

// 1. A failed turn stays Failed until the next message (drive() must not erase it to Idle).
#[tokio::test]
async fn failed_turn_state_persists_until_next_message() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state-failed");
    let turns = vec![EngineStep {
        calls: Vec::new(),
        events: Vec::new(),
        outcome: TurnOutcome::Failed {
            message: "boom".into(),
        },
    }];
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
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let summaries = svc.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present");
    assert!(
        matches!(&summary.state, ChatState::Failed { message } if message == "boom"),
        "expected Failed, got {:?}",
        summary.state
    );

    // Nothing queued and time passing must not clear it.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let summaries = svc.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present");
    assert!(
        matches!(&summary.state, ChatState::Failed { .. }),
        "Failed must persist until the next message, got {:?}",
        summary.state
    );
}

// 2. WaitingApproval/WaitingQuestion come from deps.attention.watch() for this chat's items,
// and the chat returns to its previous running state once they clear.
#[tokio::test]
async fn attention_overlay_and_revert() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state-attention");
    let (deps, fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    let (snap, _rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    assert!(matches!(snap.summary.state, ChatState::Idle));

    fakes.attention.set(vec![AttentionItem {
        id: AttentionId::new(),
        project: project.id.clone(),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 0,
        body: AttentionBody::Approval {
            tool: "write_file".into(),
            args: json!({}),
            preview: None,
            reason: None,
        },
    }]);
    let (snap, _rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    assert!(
        matches!(snap.summary.state, ChatState::WaitingApproval),
        "expected WaitingApproval, got {:?}",
        snap.summary.state
    );

    fakes.attention.set(vec![AttentionItem {
        id: AttentionId::new(),
        project: project.id.clone(),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 0,
        body: AttentionBody::Question {
            question: "which?".into(),
            options: Vec::new(),
            allow_freeform: true,
            multiple: false,
        },
    }]);
    let (snap, _rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    assert!(
        matches!(snap.summary.state, ChatState::WaitingQuestion),
        "expected WaitingQuestion, got {:?}",
        snap.summary.state
    );

    fakes.attention.set(Vec::new());
    let (snap, _rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    assert!(
        matches!(snap.summary.state, ChatState::Idle),
        "must return to the previous running state, got {:?}",
        snap.summary.state
    );
}

// 3. publish() updates step and state from ToolRunning (including WaitingAgents for spawn_agent).
#[tokio::test]
async fn publish_tool_running_sets_step_and_state() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state-toolrunning");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    svc.publish(
        &chat,
        LiveEvent::ToolRunning {
            call: CallId::new(),
            name: "read_file".into(),
            detail: "read_file src/a.rs".into(),
        },
    );
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.step.as_deref(), Some("read_file src/a.rs"));
    assert!(
        matches!(summary.state, ChatState::Tool),
        "got {:?}",
        summary.state
    );

    svc.publish(
        &chat,
        LiveEvent::ToolRunning {
            call: CallId::new(),
            name: "gakode__spawn_agent".into(),
            detail: "spawn_agent helper".into(),
        },
    );
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.step.as_deref(), Some("spawn_agent helper"));
    assert!(
        matches!(summary.state, ChatState::WaitingAgents),
        "got {:?}",
        summary.state
    );
}

// 4. cost_estimated is reversed (R-8): the engine's own cost is the estimate; a cost computed
// from a configured price is not.
#[tokio::test]
async fn cost_estimated_is_reversed_for_engine_reported_cost() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state-cost");

    let step = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::Usage {
                usage: empty_usage(),
                cost_usd: Some(0.5),
                context_tokens: None,
            },
            common::committed_assistant("ok"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let deps = common::make_deps(settings.clone(), &project, vec![step], Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.cost_usd, Some(0.5));
    assert!(
        summary.cost_estimated,
        "an engine-reported cost must be shown as an estimate"
    );

    // Our own cost, computed from a configured price, is authoritative, not an estimate.
    let info = ModelInfo {
        model: gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-a".into(),
        },
        engine: EngineKind::Native,
        context_tokens: Some(1000),
        max_output_tokens: 100,
        price: Some(gakode_core::config::Price {
            input: 1.0,
            output: 2.0,
            cache_read: 0.0,
            cache_write: 0.0,
        }),
        images: false,
    };
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let step2 = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::Usage {
                usage: Usage {
                    input: 10,
                    output: 5,
                    cache_read: 0,
                    cache_write: 0,
                },
                cost_usd: None,
                context_tokens: None,
            },
            common::committed_assistant("ok"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let native = FakeEngine::new(vec![step2]) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        models,
        engines: Engines { native, claude },
        ..base
    };
    let svc2 = ChatService::new(deps2).expect("constructs");
    let new2 = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat2 = svc2.create(new2).await.expect("create");
    let (_, mut rx2) = svc2.subscribe(&chat2, 10).await.expect("subscribe");
    svc2.send(&chat2, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx2).await;
    let summaries2 = svc2.watch().borrow().clone();
    let summary2 = summaries2.iter().find(|s| s.id == chat2).unwrap();
    assert!(summary2.cost_usd.is_some());
    assert!(
        !summary2.cost_estimated,
        "a cost computed from a configured price must not be an estimate"
    );
}

// 5. The Usage record holds the computed cost, and context_percent survives a restart when
// the model's context size is known.
#[tokio::test]
async fn usage_record_holds_cost_and_context_percent_survives_restart() {
    let config = json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "models": { "fake/model-a": { "contextTokens": 1000, "maxOutputTokens": null, "price": null, "variants": {} } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] } },
    });
    let settings = test_settings(config, vec![common::lead_agent()]);
    let project = common::make_project("state-restart-cost");

    let price = gakode_core::config::Price {
        input: 1.0,
        output: 1.0,
        cache_read: 0.0,
        cache_write: 0.0,
    };
    let info = ModelInfo {
        model: gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-a".into(),
        },
        engine: EngineKind::Native,
        context_tokens: Some(1000),
        max_output_tokens: 100,
        price: Some(price),
        images: false,
    };
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let step = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::Usage {
                usage: Usage {
                    input: 500_000,
                    output: 0,
                    cache_read: 0,
                    cache_write: 0,
                },
                cost_usd: None,
                context_tokens: Some(800),
            },
            common::committed_assistant("ok"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let native = FakeEngine::new(vec![step]) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        models,
        engines: Engines { native, claude },
        ..base
    };

    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.expect("history");
    let usage_record = history
        .iter()
        .find_map(|r| match &r.body {
            LogBody::Usage {
                cost_usd,
                context_tokens,
                ..
            } => Some((*cost_usd, *context_tokens)),
            _ => None,
        })
        .expect("usage record present");
    assert_eq!(
        usage_record.0,
        Some(0.5),
        "the computed cost must be logged, not the engine's raw None"
    );
    assert_eq!(usage_record.1, Some(800));

    // "Restart": a fresh ChatService replaying the same store.
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: store.clone(),
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    let summaries = svc2.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present after restart");
    assert_eq!(summary.cost_usd, Some(0.5), "cost must survive a restart");
    assert_eq!(
        summary.context_percent,
        Some(80),
        "context percent must be recomputed from the known model size"
    );
}

// context_tokens/context_limit are recomputed alongside context_percent, from the same known
// model size, after a restart.
#[tokio::test]
async fn recovery_restores_context_tokens() {
    let config = json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "models": { "fake/model-a": { "contextTokens": 1000, "maxOutputTokens": null, "price": null, "variants": {} } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] } },
    });
    let settings = test_settings(config, vec![common::lead_agent()]);
    let project = common::make_project("state-restart-context-tokens");

    let step = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::Usage {
                usage: empty_usage(),
                cost_usd: None,
                context_tokens: Some(800),
            },
            common::committed_assistant("ok"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let native = FakeEngine::new(vec![step]) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };

    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    // "Restart": a fresh ChatService replaying the same store.
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: store.clone(),
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    let summaries = svc2.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present after restart");
    assert_eq!(
        summary.context_tokens,
        Some(800),
        "context_tokens must survive a restart"
    );
    assert_eq!(
        summary.context_limit,
        Some(1000),
        "context_limit must be recomputed from the known model size"
    );
}

// Context numbers without a configured model size: the limit stays unknown, but the reported
// tokens must still survive a restart.
#[tokio::test]
async fn recovery_sets_context_tokens_even_when_the_limit_is_unknown() {
    let config = json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] } },
    });
    let settings = test_settings(config, vec![common::lead_agent()]);
    let project = common::make_project("state-restart-context-no-cap");

    let step = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::Usage {
                usage: empty_usage(),
                cost_usd: None,
                context_tokens: Some(300),
            },
            common::committed_assistant("ok"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let native = FakeEngine::new(vec![step]) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };

    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: store.clone(),
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    let summaries = svc2.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == chat)
        .expect("chat present after restart");
    assert_eq!(
        summary.context_tokens,
        Some(300),
        "context_tokens must survive a restart even without a configured model size"
    );
    assert_eq!(summary.context_limit, None);
    assert_eq!(summary.context_percent, None);
}

fn empty_usage() -> Usage {
    Usage {
        input: 1,
        output: 1,
        cache_read: 0,
        cache_write: 0,
    }
}
