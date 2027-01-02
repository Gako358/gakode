mod common;

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{CallId, ChatId, ProjectId};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

// 6. The cancellation token exists before ensure_prompt (which can wait on a project start);
// cancelling ends the wait and gives the turn a Cancelled finish.
#[tokio::test]
async fn cancel_ends_the_wait_for_project_start() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-cancel-wait");
    let scripted = common::ScriptedProjects::new(&project, common::ReadyMode::Forever);
    let deps = common::make_deps_with_projects(settings.clone(), scripted, Vec::new(), Vec::new());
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
    tokio::time::sleep(Duration::from_millis(50)).await;
    svc.cancel(&chat).await.expect("cancel");

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        common::wait_for_turn_finished(&mut rx),
    )
    .await;
    assert!(
        result.is_ok(),
        "cancelling must end the wait for the project, not hang forever"
    );

    let history = svc.history(&chat, u64::MAX, 100).await.expect("history");
    let finished = history
        .iter()
        .find_map(|r| match &r.body {
            LogBody::TurnFinished { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .expect("TurnFinished logged");
    assert!(
        matches!(finished, FinishKind::Cancelled),
        "got {finished:?}"
    );
}

struct StalledInfoRegistry {
    info: ModelInfo,
    client: Arc<dyn ModelClient>,
    started: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl ModelRegistry for StalledInfoRegistry {
    async fn info(&self, _model: &gakode_core::config::ModelRef) -> Result<ModelInfo, ModelError> {
        if let Some(tx) = self.started.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let release = { self.release.lock().unwrap().take() };
        if let Some(release) = release {
            let _ = release.await;
        }
        Ok(self.info.clone())
    }

    async fn client(
        &self,
        _model: &gakode_core::config::ModelRef,
    ) -> Result<Arc<dyn ModelClient>, ModelError> {
        Ok(self.client.clone())
    }

    fn refresh(&self) {}
}

#[tokio::test]
async fn cancel_ends_stalled_model_lookup_before_engine_run() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-cancel-model-info");
    let (started_tx, started_rx) = oneshot::channel();
    let (_release_tx, release_rx) = oneshot::channel::<()>();
    let stalled: Arc<dyn ModelRegistry> = Arc::new(StalledInfoRegistry {
        info: common::model_info("fake", "model-a", EngineKind::Native),
        client: FakeModel::new(Vec::new()) as Arc<dyn ModelClient>,
        started: Mutex::new(Some(started_tx)),
        release: Mutex::new(Some(release_rx)),
    });
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        models: stalled,
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");
    let chat = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");

    let (_, mut rx) = svc.subscribe(&chat, 20).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    started_rx.await.expect("stalled model lookup reached");
    svc.cancel(&chat).await.expect("cancel");

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        common::wait_for_turn_finished(&mut rx),
    )
    .await;
    assert!(result.is_ok(), "cancel must end stalled model lookup");

    let history = svc.history(&chat, u64::MAX, 100).await.expect("history");
    let finished = history
        .iter()
        .find_map(|r| match &r.body {
            LogBody::TurnFinished { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .expect("TurnFinished logged");
    assert!(
        matches!(finished, FinishKind::Cancelled),
        "got {finished:?}"
    );
}

// 7. ensure_prompt failing (including a failed project ready()) must not drop the message:
// TurnStarted, the message and TurnFinished{failed} are logged and the chat shows Failed.
#[tokio::test]
async fn ensure_prompt_failure_logs_turn_and_shows_failed() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-ensure-fail");
    let scripted = common::ScriptedProjects::new(
        &project,
        common::ReadyMode::Fail(WorkerError::Crashed {
            message: "worker crashed".into(),
        }),
    );
    let deps = common::make_deps_with_projects(settings.clone(), scripted, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "do not disappear".into(),
        }],
    )
    .await
    .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.expect("history");
    assert!(
        history
            .iter()
            .any(|r| matches!(r.body, LogBody::TurnStarted { .. })),
        "TurnStarted must be logged"
    );
    let message_logged = history.iter().any(|r| {
        matches!(&r.body, LogBody::Message { message, .. }
            if message.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "do not disappear")))
    });
    assert!(
        message_logged,
        "the user's message must not disappear without a trace"
    );
    let failed = history.iter().any(|r| {
        matches!(
            &r.body,
            LogBody::TurnFinished {
                outcome: FinishKind::Failed,
                error: Some(_),
                ..
            }
        )
    });
    assert!(failed, "TurnFinished must record the failure");

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert!(
        matches!(summary.state, ChatState::Failed { .. }),
        "got {:?}",
        summary.state
    );
}

// 8. TurnStarted is logged before the turn's first Message.
#[tokio::test]
async fn turn_started_logged_before_first_message() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-order");
    let deps = common::make_deps(
        settings.clone(),
        &project,
        vec![common::completed_step("ok")],
        Vec::new(),
    );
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
    let turn_started_seq = history
        .iter()
        .find(|r| matches!(r.body, LogBody::TurnStarted { .. }))
        .map(|r| r.seq)
        .expect("TurnStarted present");
    let first_message_seq = history
        .iter()
        .find(|r| matches!(r.body, LogBody::Message { .. }))
        .map(|r| r.seq)
        .expect("a message is logged");
    assert!(
        turn_started_seq < first_message_seq,
        "TurnStarted (seq {turn_started_seq}) must precede the first Message (seq {first_message_seq})"
    );
}

// 9. initiator is User only for a user message in a primary, non-follow-up turn; sub-agent
// turns and follow-ups are Agent.
#[tokio::test]
async fn initiator_is_agent_for_subagent_and_follow_up() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("turn-initiator");

    let native = FakeEngine::new(vec![
        common::completed_step("first"),
        common::completed_step("second"),
        common::completed_step("sub"),
    ]);
    let native_dyn = native.clone() as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let fake_projects = FakeProjects::new(
        WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: Vec::new(),
            agents_md: Vec::new(),
        },
        |_req| {
            Ok(WorkerResponse::Hooks {
                outcome: HookOutcome {
                    follow_up: Some("more".into()),
                    ..common::empty_hook_outcome()
                },
            })
        },
    );
    fake_projects.set_projects(vec![project.clone()]);
    let gateway = FakeGateway::new(Vec::new(), |_call| ToolResult::text(""));
    let attention = FakeAttention::new();
    let info = common::model_info("fake", "model-a", EngineKind::Native);
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let deps = ChatDeps {
        settings: settings.clone(),
        store: MemoryStore::new(),
        projects: fake_projects,
        gateway,
        attention,
        engines: Engines {
            native: native_dyn,
            claude,
        },
        models,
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
    common::wait_for_turn_finished(&mut rx).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let inputs = native.inputs();
    assert!(
        inputs.len() >= 2,
        "expected at least 2 turns, got {}",
        inputs.len()
    );
    assert!(
        matches!(inputs[0].initiator, Initiator::User),
        "a user message in a primary chat must be User"
    );
    assert!(
        matches!(inputs[1].initiator, Initiator::Agent),
        "a follow-up turn must be Agent"
    );

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = chat.clone();
    ctx.root_chat = chat.clone();
    ctx.profile = "test".into();
    let report = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "t".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("subagent runs");
    assert_eq!(report.status, ToolStatus::Ok);
    let inputs = native.inputs();
    let last = inputs.last().unwrap();
    assert!(
        matches!(last.initiator, Initiator::Agent),
        "a sub-agent turn must be Agent"
    );
}

// 10. HookInput.session_id is the project id, not the chat id.
#[tokio::test]
async fn hook_input_session_id_is_project_id() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-hook-session");
    let captured: Arc<Mutex<Option<HookInput>>> = Arc::new(Mutex::new(None));
    let captured2 = captured.clone();
    let deps = common::make_deps_with_hook(
        settings.clone(),
        &project,
        vec![common::completed_step("ok")],
        Vec::new(),
        move |req| {
            if let WorkerRequest::Hooks { input, .. } = req {
                *captured2.lock().unwrap() = Some(input.clone());
            }
            Ok(WorkerResponse::Hooks {
                outcome: common::empty_hook_outcome(),
            })
        },
    );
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

    let input = captured.lock().unwrap().clone().expect("hook was called");
    assert_eq!(
        input.session_id,
        project.id.as_str(),
        "session_id must be the project id, not the chat id"
    );
}

// 11. Before a turn, compact when the known context use is at 80% of a known size (native
// engine only).
#[tokio::test]
async fn proactive_compaction_before_turn_at_80_percent_context() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-proactive-compact");
    let step1 = EngineStep {
        calls: Vec::new(),
        events: vec![
            TurnEvent::Usage {
                usage: Usage {
                    input: 1,
                    output: 1,
                    cache_read: 0,
                    cache_write: 0,
                },
                cost_usd: None,
                context_tokens: Some(90_000),
            },
            common::committed_assistant("first"),
        ],
        outcome: TurnOutcome::Completed,
    };
    let step2 = common::completed_step("second");
    let deps = common::make_deps(settings.clone(), &project, vec![step1, step2], Vec::new());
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
    let summaries = svc.watch().borrow().clone();
    assert_eq!(
        summaries
            .iter()
            .find(|s| s.id == chat)
            .unwrap()
            .context_percent,
        Some(90)
    );

    svc.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.expect("history");
    let compaction_seq = history
        .iter()
        .find(|r| matches!(r.body, LogBody::Compaction { .. }))
        .map(|r| r.seq)
        .expect("a proactive compaction must run");
    let second_turn_started_seq = history
        .iter()
        .filter(|r| matches!(r.body, LogBody::TurnStarted { .. }))
        .nth(1)
        .map(|r| r.seq)
        .expect("second TurnStarted present");
    assert!(
        compaction_seq < second_turn_started_seq,
        "compaction must happen before the turn it protects"
    );
}

struct ScriptEngine {
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    release: tokio::sync::Mutex<Option<oneshot::Receiver<()>>>,
    inputs: tokio::sync::Mutex<Vec<TurnInput>>,
}

#[async_trait::async_trait]
impl TurnEngine for ScriptEngine {
    async fn run_turn(
        &self,
        input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        self.inputs.lock().await.push(input);
        if let Some(tx) = self.started.lock().await.take() {
            let _ = tx.send(());
            if let Some(release) = self.release.lock().await.take() {
                let _ = release.await;
            }
        }
        let _ = events.send(common::committed_assistant("done")).await;
        TurnOutcome::Completed
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok("engine-compact-not-used".into())
    }
}

// 12. request_compaction during a turn is applied after it finishes (never between a call and
// its result), and the engine state is cleared in memory.
#[tokio::test]
async fn request_compaction_during_turn_is_applied_after() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-deferred-compaction");

    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let engine = Arc::new(ScriptEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
        inputs: tokio::sync::Mutex::new(Vec::new()),
    });
    let native = engine.clone() as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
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
    started_rx.await.expect("turn started");

    svc.request_compaction(&chat, "mid-turn summary".into())
        .await
        .expect("request_compaction");
    let mid_history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    assert!(
        !mid_history
            .iter()
            .any(|r| matches!(r.body, LogBody::Compaction { .. })),
        "must not apply while the call is still running"
    );

    release_tx.send(()).unwrap();
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    let compaction = history
        .iter()
        .find(|r| matches!(r.body, LogBody::Compaction { .. }))
        .expect("compaction applied after the turn");
    let turn_finished_seq = history
        .iter()
        .find(|r| matches!(r.body, LogBody::TurnFinished { .. }))
        .unwrap()
        .seq;
    assert!(
        compaction.seq > turn_finished_seq,
        "the Compaction record must be written after TurnFinished"
    );

    // A later turn must see a cleared engine_state (in memory).
    svc.send(
        &chat,
        vec![Part::Text {
            text: "again".into(),
        }],
    )
    .await
    .expect("send");
    common::wait_for_turn_finished(&mut rx).await;
    let last_input = engine
        .inputs
        .lock()
        .await
        .last()
        .unwrap()
        .engine_state
        .clone();
    assert!(
        last_input.is_none(),
        "engine_state must be cleared by the deferred compaction"
    );
}

struct CancelAwareCompactionEngine {
    compact_started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    run_count: tokio::sync::Mutex<u32>,
}

#[async_trait::async_trait]
impl TurnEngine for CancelAwareCompactionEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        *self.run_count.lock().await += 1;
        let _ = events.send(common::committed_assistant("after")).await;
        TurnOutcome::Completed
    }

    async fn compact(
        &self,
        _input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        if let Some(tx) = self.compact_started.lock().await.take() {
            let _ = tx.send(());
        }
        cancel.cancelled().await;
        Err(ModelError {
            kind: ModelErrorKind::Cancelled,
            status: None,
            message: "cancelled".into(),
        })
    }
}

#[tokio::test]
async fn explicit_compact_is_serialized_with_send_and_cancel() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-compact-serialize");
    let (compact_started_tx, compact_started_rx) = oneshot::channel();
    let engine = Arc::new(CancelAwareCompactionEngine {
        compact_started: tokio::sync::Mutex::new(Some(compact_started_tx)),
        run_count: tokio::sync::Mutex::new(0),
    });
    let native = engine.clone() as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");
    let chat = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");

    let svc2 = svc.clone();
    let chat2 = chat.clone();
    let compact_task = tokio::spawn(async move { svc2.compact(&chat2).await });
    compact_started_rx.await.expect("explicit compact started");

    svc.send(
        &chat,
        vec![Part::Text {
            text: "during compact".into(),
        }],
    )
    .await
    .expect("send during compact");
    svc.cancel(&chat).await.expect("cancel");

    let compact_result = tokio::time::timeout(Duration::from_secs(3), compact_task)
        .await
        .expect("compact task completes")
        .expect("join");
    assert!(
        matches!(compact_result, Err(ServiceError::Failed { .. })),
        "cancelling explicit compact should surface as a cancelled failure, got {compact_result:?}"
    );

    let (_, mut rx) = svc.subscribe(&chat, 100).await.expect("subscribe");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "after cancel".into(),
        }],
    )
    .await
    .expect("send after cancel");
    common::wait_for_turn_finished(&mut rx).await;

    let runs = *engine.run_count.lock().await;
    assert_eq!(runs, 1, "only the post-cancel message should run");

    let history = svc.history(&chat, u64::MAX, 200).await.expect("history");
    let during_compact_logged = history.iter().any(|r| {
        matches!(&r.body, LogBody::Message { message, .. }
            if message.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "during compact")))
    });
    assert!(
        !during_compact_logged,
        "cancel must drop sends queued during explicit compaction"
    );
}

// 13. History handed to an engine is always repaired: every ToolCall gets a ToolOutput,
// Interrupted if it never got one.
#[tokio::test]
async fn history_given_to_engine_is_repaired() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-repair");
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "read_file".into(),
        args: serde_json::json!({}),
    };
    let step1 = EngineStep {
        calls: Vec::new(),
        events: vec![TurnEvent::Committed {
            message: Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        }],
        outcome: TurnOutcome::Completed,
    };
    let step2 = common::completed_step("second");
    let native = FakeEngine::new(vec![step1, step2]);
    let native_dyn = native.clone() as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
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
    svc.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let inputs = native.inputs();
    let second_input = &inputs[1];
    let has_interrupted_output = second_input.history.iter().any(|m| {
        m.parts.iter().any(|p| matches!(p, Part::ToolOutput { call_id, result, .. } if call_id == &call.id && matches!(result.status, ToolStatus::Interrupted)))
    });
    assert!(
        has_interrupted_output,
        "a ToolCall without a result must get a synthesized Interrupted output"
    );
}

struct FlakyStore {
    inner: Arc<dyn ChatStore>,
    remaining: Mutex<usize>,
}

impl ChatStore for FlakyStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        let mut remaining = self.remaining.lock().unwrap();
        let prev = *remaining;
        *remaining = remaining.saturating_sub(1);
        drop(remaining);
        if prev == 0 {
            Err(io::Error::other("flaky store failure"))
        } else {
            self.inner.append(chat, body)
        }
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        self.inner.read(chat)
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

async fn wait_for_state(svc: &Arc<ChatService>, chat: &ChatId, pred: impl Fn(&ChatState) -> bool) {
    for _ in 0..100 {
        let summaries = svc.watch().borrow().clone();
        if let Some(s) = summaries.iter().find(|s| &s.id == chat)
            && pred(&s.state)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("state predicate never became true");
}

// 14. Store errors are not ignored for Message, TurnStarted and TurnFinished: the turn fails
// visibly instead of silently dropping the record.
#[tokio::test]
async fn store_errors_fail_the_turn_visibly() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-store-error");
    let (base, _fakes) = common::make_deps_with_fakes(
        settings.clone(),
        &project,
        vec![common::completed_step("ok")],
        Vec::new(),
    );
    let store = base.store.clone();
    let flaky = Arc::new(FlakyStore {
        inner: store,
        remaining: Mutex::new(1),
    });
    let deps = ChatDeps {
        store: flaky,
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

    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    wait_for_state(&svc, &chat, |s| matches!(s, ChatState::Failed { .. })).await;
}

struct CancelableCompactionEngine {
    run_count: tokio::sync::Mutex<u32>,
    compact_started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    compact_blocks_remaining: tokio::sync::Mutex<u32>,
}

#[async_trait::async_trait]
impl TurnEngine for CancelableCompactionEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        let mut count = self.run_count.lock().await;
        let idx = *count;
        *count += 1;
        drop(count);
        if idx == 0 {
            let _ = events
                .send(TurnEvent::Usage {
                    usage: Usage {
                        input: 1,
                        output: 1,
                        cache_read: 0,
                        cache_write: 0,
                    },
                    cost_usd: None,
                    context_tokens: Some(90_000),
                })
                .await;
        }
        let _ = events.send(common::committed_assistant("ok")).await;
        TurnOutcome::Completed
    }

    async fn compact(
        &self,
        _input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        let mut blocks_remaining = self.compact_blocks_remaining.lock().await;
        if *blocks_remaining > 0 {
            *blocks_remaining -= 1;
            drop(blocks_remaining);
            if let Some(tx) = self.compact_started.lock().await.take() {
                let _ = tx.send(());
            }
            cancel.cancelled().await;
            return Err(ModelError {
                kind: ModelErrorKind::Cancelled,
                status: None,
                message: "cancelled".into(),
            });
        }
        Ok("summary".into())
    }
}

#[tokio::test]
async fn cancel_during_preturn_compaction_allows_next_message() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-cancel-preturn-compaction");
    let (compact_started_tx, compact_started_rx) = oneshot::channel();
    let engine = Arc::new(CancelableCompactionEngine {
        run_count: tokio::sync::Mutex::new(0),
        compact_started: tokio::sync::Mutex::new(Some(compact_started_tx)),
        compact_blocks_remaining: tokio::sync::Mutex::new(1),
    });
    let native = engine as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");

    let chat = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");
    let (_, mut rx) = svc.subscribe(&chat, 20).await.expect("subscribe");

    svc.send(&chat, vec![Part::Text { text: "one".into() }])
        .await
        .expect("send one");
    common::wait_for_turn_finished(&mut rx).await;

    svc.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .expect("send two");
    compact_started_rx.await.expect("compaction started");
    svc.cancel(&chat).await.expect("cancel");
    tokio::time::timeout(
        Duration::from_secs(3),
        common::wait_for_turn_finished(&mut rx),
    )
    .await
    .expect("cancel should stop the preturn compaction wait");

    svc.send(
        &chat,
        vec![Part::Text {
            text: "three".into(),
        }],
    )
    .await
    .expect("send three");
    tokio::time::timeout(
        Duration::from_secs(3),
        common::wait_for_turn_finished(&mut rx),
    )
    .await
    .expect("next message should still run");
}

struct HookCancelProjects {
    projects: tokio::sync::watch::Sender<Vec<ProjectSummary>>,
    hook_started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    blocked_once: tokio::sync::Mutex<bool>,
}

impl HookCancelProjects {
    fn new(project: &ProjectSummary, hook_started: oneshot::Sender<()>) -> Arc<Self> {
        let (projects, _rx) = tokio::sync::watch::channel(vec![project.clone()]);
        Arc::new(Self {
            projects,
            hook_started: tokio::sync::Mutex::new(Some(hook_started)),
            blocked_once: tokio::sync::Mutex::new(false),
        })
    }
}

#[async_trait::async_trait]
impl Projects for HookCancelProjects {
    fn watch(&self) -> tokio::sync::watch::Receiver<Vec<ProjectSummary>> {
        self.projects.subscribe()
    }

    async fn open(
        &self,
        root: std::path::PathBuf,
        _mode: OpenMode,
    ) -> Result<ProjectId, ServiceError> {
        Ok(ProjectId::from_root(&root))
    }

    async fn close(&self, _id: &ProjectId) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn restart(&self, _id: &ProjectId) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn forget(&self, _id: &ProjectId) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn discover(&self) -> Result<Vec<std::path::PathBuf>, ServiceError> {
        Ok(Vec::new())
    }

    async fn worker(
        &self,
        _id: &ProjectId,
        req: WorkerRequest,
        _progress: Option<tokio::sync::mpsc::Sender<ToolProgress>>,
        cancel: CancellationToken,
    ) -> Result<WorkerResponse, WorkerError> {
        if let WorkerRequest::Hooks {
            kind: gakode_core::config::HookKind::PostRequest,
            ..
        } = req
        {
            let mut blocked_once = self.blocked_once.lock().await;
            if !*blocked_once {
                *blocked_once = true;
                drop(blocked_once);
                if let Some(tx) = self.hook_started.lock().await.take() {
                    let _ = tx.send(());
                }
                cancel.cancelled().await;
                return Err(WorkerError::Cancelled);
            }
            return Ok(WorkerResponse::Hooks {
                outcome: HookOutcome {
                    follow_up: Some("allowed follow-up".into()),
                    ..common::empty_hook_outcome()
                },
            });
        }
        Ok(WorkerResponse::Hooks {
            outcome: common::empty_hook_outcome(),
        })
    }

    async fn ready(&self, _id: &ProjectId) -> Result<WorkerReady, WorkerError> {
        Ok(WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: Vec::new(),
            agents_md: Vec::new(),
        })
    }

    fn set_client_env(&self, _env: BTreeMap<String, String>) {}

    async fn shutdown(&self) {}
}

#[tokio::test]
async fn cancel_during_post_request_hook_suppresses_follow_up() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("turn-cancel-post-hook");
    let (hook_started_tx, hook_started_rx) = oneshot::channel();
    let projects = HookCancelProjects::new(&project, hook_started_tx) as Arc<dyn Projects>;
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects,
        vec![
            common::completed_step("ok"),
            common::completed_step("after"),
        ],
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");

    let chat = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");
    let (_, mut rx) = svc.subscribe(&chat, 20).await.expect("subscribe");

    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    hook_started_rx.await.expect("hook started");
    svc.cancel(&chat).await.expect("cancel");
    common::wait_for_turn_finished(&mut rx).await;

    tokio::time::sleep(Duration::from_millis(100)).await;
    let finished_before = svc
        .history(&chat, u64::MAX, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| matches!(r.body, LogBody::TurnFinished { .. }))
        .count();
    assert_eq!(
        finished_before, 1,
        "cancelled hook must not enqueue follow-up"
    );

    svc.send(
        &chat,
        vec![Part::Text {
            text: "next".into(),
        }],
    )
    .await
    .expect("send next");
    common::wait_for_turn_finished(&mut rx).await;
}
