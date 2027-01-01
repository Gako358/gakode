mod common;

use std::io;
use std::sync::Arc;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{ChatId, TurnId};

fn chat_created(project: &ProjectSummary, agent: &str, parent: Option<ChatId>) -> LogBody {
    LogBody::ChatCreated {
        project: project.id.clone(),
        root: project.root.clone(),
        agent: agent.into(),
        profile: "test".into(),
        engine: EngineKind::Native,
        parent,
        title: "t".into(),
    }
}

// State after a daemon restart: Failed and Interrupted from a *finished* turn are kept until
// the next message starts a new one.
#[tokio::test]
async fn recovery_keeps_failed_state_from_a_finished_turn() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("recovery2-failed-state");
    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let store = MemoryStore::new();
    store
        .create(&chat_id, chat_created(&project, "lead", None))
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::TurnStarted {
                turn: turn.clone(),
                model: gakode_core::config::ModelRef {
                    provider: "fake".into(),
                    model: "model-a".into(),
                },
                variant: None,
                command: None,
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::TurnFinished {
                turn,
                outcome: FinishKind::Failed,
                error: Some("boom".into()),
            },
        )
        .unwrap();

    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let svc = ChatService::new(deps).expect("recovers");
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat_id).unwrap();
    assert!(
        matches!(&summary.state, ChatState::Failed { message } if message == "boom"),
        "got {:?}",
        summary.state
    );
}

#[tokio::test]
async fn recovery_keeps_interrupted_state_from_a_finished_turn() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("recovery2-interrupted-state");
    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let store = MemoryStore::new();
    store
        .create(&chat_id, chat_created(&project, "lead", None))
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::TurnStarted {
                turn: turn.clone(),
                model: gakode_core::config::ModelRef {
                    provider: "fake".into(),
                    model: "model-a".into(),
                },
                variant: None,
                command: None,
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::TurnFinished {
                turn,
                outcome: FinishKind::Interrupted,
                error: None,
            },
        )
        .unwrap();

    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let svc = ChatService::new(deps).expect("recovers");
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat_id).unwrap();
    assert!(
        matches!(&summary.state, ChatState::Interrupted),
        "got {:?}",
        summary.state
    );
}

#[tokio::test]
async fn recovery_replays_profile_and_agent_changes_to_model_choice() {
    let helper = common::helper_agent();
    let settings = test_settings(
        serde_json::json!({
            "defaultAgent": "lead",
            "defaultProfile": "p1",
            "agentsFile": "/dev/null",
            "agentsFileJailed": "/dev/null",
            "agentsFileUnjailed": "/dev/null",
            "providers": {
                "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null },
                "alt": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null }
            },
            "profiles": {
                "p1": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] },
                "p2": {
                    "default": { "model": "fake/model-b", "variant": null },
                    "agents": { "helper": { "model": "alt/model-c", "variant": "high" } },
                    "extraModels": []
                }
            }
        }),
        vec![common::lead_agent(), helper],
    );
    let project = common::make_project("recovery2-profile-agent-model");
    let chat_id = ChatId::new();
    let store = MemoryStore::new();
    store
        .create(
            &chat_id,
            LogBody::ChatCreated {
                project: project.id.clone(),
                root: project.root.clone(),
                agent: "lead".into(),
                profile: "p1".into(),
                engine: EngineKind::Native,
                parent: None,
                title: "t".into(),
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::Changed {
                change: ChatChange::Profile {
                    profile: "p2".into(),
                },
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::Changed {
                change: ChatChange::Agent {
                    agent: "helper".into(),
                },
            },
        )
        .unwrap();

    let deps =
        common::make_deps_with_store(settings, &project, Vec::new(), Vec::new(), store.clone());
    let svc = ChatService::new(deps).expect("recovers");
    let summary = svc
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == chat_id)
        .cloned()
        .expect("chat summary present");
    assert_eq!(summary.profile, "p2");
    assert_eq!(summary.agent, "helper");
    assert_eq!(
        summary.model,
        gakode_core::config::ModelRef {
            provider: "alt".into(),
            model: "model-c".into()
        }
    );
    assert_eq!(summary.variant.as_deref(), Some("high"));
}

#[tokio::test]
async fn recovery_does_not_restore_stale_turn_model_when_profile_is_now_removed() {
    let settings = test_settings(
        serde_json::json!({
            "defaultAgent": "lead",
            "defaultProfile": "p1",
            "agentsFile": "/dev/null",
            "agentsFileJailed": "/dev/null",
            "agentsFileUnjailed": "/dev/null",
            "providers": {
                "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null }
            },
            "profiles": {
                "p1": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] }
            }
        }),
        vec![common::lead_agent()],
    );
    let project = common::make_project("recovery2-stale-model");
    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let store = MemoryStore::new();
    store
        .create(
            &chat_id,
            LogBody::ChatCreated {
                project: project.id.clone(),
                root: project.root.clone(),
                agent: "lead".into(),
                profile: "p1".into(),
                engine: EngineKind::Native,
                parent: None,
                title: "t".into(),
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::Changed {
                change: ChatChange::Profile {
                    profile: "removed".into(),
                },
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::TurnStarted {
                turn,
                model: gakode_core::config::ModelRef {
                    provider: "fake".into(),
                    model: "model-a".into(),
                },
                variant: Some("high".into()),
                command: None,
            },
        )
        .unwrap();

    let deps =
        common::make_deps_with_store(settings, &project, Vec::new(), Vec::new(), store.clone());
    let svc = ChatService::new(deps).expect("recovers");
    let summary = svc
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == chat_id)
        .cloned()
        .expect("chat summary present");
    assert_eq!(summary.profile, "removed");
    assert_eq!(
        summary.model,
        gakode_core::config::ModelRef {
            provider: String::new(),
            model: String::new()
        }
    );
    assert_eq!(summary.variant, None);
}

#[tokio::test]
async fn recovery_keeps_turn_model_override_when_it_is_still_allowed() {
    let settings = test_settings(
        serde_json::json!({
            "defaultAgent": "lead",
            "defaultProfile": "p1",
            "agentsFile": "/dev/null",
            "agentsFileJailed": "/dev/null",
            "agentsFileUnjailed": "/dev/null",
            "providers": {
                "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null }
            },
            "profiles": {
                "p1": {
                    "default": { "model": "fake/model-a", "variant": null },
                    "agents": {},
                    "extraModels": ["fake/model-b"]
                }
            }
        }),
        vec![common::lead_agent()],
    );
    let project = common::make_project("recovery2-turn-override");
    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let store = MemoryStore::new();
    store
        .create(
            &chat_id,
            LogBody::ChatCreated {
                project: project.id.clone(),
                root: project.root.clone(),
                agent: "lead".into(),
                profile: "p1".into(),
                engine: EngineKind::Native,
                parent: None,
                title: "t".into(),
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::TurnStarted {
                turn,
                model: gakode_core::config::ModelRef {
                    provider: "fake".into(),
                    model: "model-b".into(),
                },
                variant: Some("high".into()),
                command: None,
            },
        )
        .unwrap();

    let deps =
        common::make_deps_with_store(settings, &project, Vec::new(), Vec::new(), store.clone());
    let svc = ChatService::new(deps).expect("recovers");
    let summary = svc
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == chat_id)
        .cloned()
        .expect("chat summary present");
    assert_eq!(
        summary.model,
        gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-b".into()
        }
    );
    assert_eq!(summary.variant.as_deref(), Some("high"));
}

// A Compacted event from the engine (mid-turn, distinct from compact()/request_compaction())
// clears engine_state and resets the frozen prompt, in memory and in recovery.
#[tokio::test]
async fn engine_compacted_event_clears_engine_state_and_prompt_in_memory_and_recovery() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("recovery2-compacted-event");

    let step1 = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::EngineState {
                state: serde_json::json!({"k": "v"}),
            },
            TurnEvent::Compacted {
                summary: "compacted summary".into(),
            },
            common::committed_assistant("first"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let native = FakeEngine::new(vec![step1]);
    let native_dyn = native.clone() as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines {
            native: native_dyn,
            claude,
        },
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

    svc.send(&chat, vec![Part::Text { text: "one".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    assert!(
        history
            .iter()
            .any(|r| matches!(r.body, LogBody::Compaction { .. })),
        "the engine's Compacted event must be logged as a Compaction record"
    );
    let prompt_records_before_restart = history
        .iter()
        .filter(|r| matches!(r.body, LogBody::Prompt { .. }))
        .count();
    assert_eq!(
        prompt_records_before_restart, 1,
        "only the first turn's prompt must exist so far"
    );

    // "Restart" right after the Compacted event, before any new turn rebuilds a prompt: a
    // fresh service replaying the same store must show the reset (prompt=None,
    // engine_state=None), not reload what the Compacted event just discarded.
    let native2 = FakeEngine::new(vec![common::completed_step("two")]);
    let native2_dyn = native2.clone() as Arc<dyn TurnEngine>;
    let claude2 = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: store.clone(),
        engines: Engines {
            native: native2_dyn,
            claude: claude2,
        },
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    let (_, mut rx2) = svc2.subscribe(&chat, 10).await.expect("subscribe");
    svc2.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx2).await;

    let input = &native2.inputs()[0];
    assert!(
        input.engine_state.is_none(),
        "engine_state must be cleared by recovery, not reloaded from before the compaction"
    );

    let history2 = svc2.history(&chat, u64::MAX, 100).await.unwrap();
    let prompt_records_after_restart = history2
        .iter()
        .filter(|r| matches!(r.body, LogBody::Prompt { .. }))
        .count();
    assert_eq!(
        prompt_records_after_restart, 2,
        "recovery must rebuild the prompt rather than reuse the one from before the compaction"
    );
}

// A sub-agent chat whose log names a parent that never loaded (or never existed) is
// self-rooted instead of left pointing at a missing chat.
#[tokio::test]
async fn orphaned_subagent_without_its_parent_self_roots() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("recovery2-orphan");
    let missing_parent = ChatId::new();
    let sub_id = ChatId::new();
    let store = MemoryStore::new();
    store
        .create(
            &sub_id,
            chat_created(&project, "helper", Some(missing_parent)),
        )
        .unwrap();

    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let svc = ChatService::new(deps).expect("recovers despite the missing parent");
    let summaries = svc.watch().borrow().clone();
    let summary = summaries
        .iter()
        .find(|s| s.id == sub_id)
        .expect("the orphaned sub-agent chat must still load");
    assert_eq!(
        summary.parent, None,
        "an orphaned sub-agent chat is self-rooted, not left pointing at a missing parent"
    );

    let history = svc.history(&sub_id, u64::MAX, 10).await.unwrap();
    assert!(!history.is_empty());
}

struct DamagedStore {
    inner: Arc<dyn ChatStore>,
    damaged: ChatId,
}

impl ChatStore for DamagedStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.append(chat, body)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        if chat == &self.damaged {
            Err(io::Error::other("damaged log"))
        } else {
            self.inner.read(chat)
        }
    }

    fn list(&self) -> io::Result<Vec<ChatId>> {
        self.inner.list()
    }

    fn delete(&self, chat: &ChatId) -> io::Result<()> {
        self.inner.delete(chat)
    }

    fn put_blob(&self, chat: &ChatId, data: &[u8]) -> io::Result<String> {
        self.inner.put_blob(chat, data)
    }

    fn get_blob(&self, chat: &ChatId, sha: &str) -> io::Result<Vec<u8>> {
        self.inner.get_blob(chat, sha)
    }
}

// One damaged chat log does not stop the daemon from starting: the others still load, and the
// damaged one is only reported (not propagated as a startup error).
#[tokio::test]
async fn one_damaged_chat_log_does_not_stop_the_others_from_loading() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("recovery2-damaged");
    let good_id = ChatId::new();
    let damaged_id = ChatId::new();
    let store = MemoryStore::new();
    store
        .create(&good_id, chat_created(&project, "lead", None))
        .unwrap();
    store
        .create(&damaged_id, chat_created(&project, "lead", None))
        .unwrap();

    let damaged_store = Arc::new(DamagedStore {
        inner: store.clone(),
        damaged: damaged_id.clone(),
    });
    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        damaged_store,
    );
    let svc =
        ChatService::new(deps).expect("the daemon must still start despite one damaged chat log");

    let summaries = svc.watch().borrow().clone();
    assert!(
        summaries.iter().any(|s| s.id == good_id),
        "the good chat must still load"
    );
    assert!(
        !summaries.iter().any(|s| s.id == damaged_id),
        "the damaged chat must not load"
    );
}

#[tokio::test]
async fn allow_all_is_off_for_a_new_chat_and_survives_a_restart_until_turned_off() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("recovery2-allow-all");
    let store = MemoryStore::new();
    let start = || {
        ChatService::new(common::make_deps_with_store(
            settings.clone(),
            &project,
            Vec::new(),
            Vec::new(),
            store.clone(),
        ))
        .expect("starts")
    };
    let svc = start();
    let chat = svc
        .create(gakode_contracts::NewChat {
            project: project.id.clone(),
            agent: None,
            profile: None,
            title: None,
        })
        .await
        .unwrap();
    assert!(!svc.allow_all(&chat));

    for on in [true, false] {
        start()
            .update(&chat, ChatChange::AllowAll { on })
            .await
            .unwrap();
        let recovered = start();
        assert_eq!(recovered.allow_all(&chat), on);
        assert_eq!(recovered.watch().borrow()[0].allow_all, on);
    }
}
