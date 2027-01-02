mod common;

use std::sync::Arc;
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::ChatId;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

// 15. IF-07: the log keeps the typed slash command text; TurnStarted carries the command
// name; the engine gets the expanded text. Recovery re-expands with the current command, and
// falls back to the typed text if the command no longer exists.
#[tokio::test]
async fn slash_command_log_keeps_typed_text_and_recovery_reexpands() {
    let command = CommandDef {
        name: "fix".into(),
        description: "fix".into(),
        body: "Please fix: $ARGS".into(),
    };
    let settings = common::settings_with_commands(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent()],
        vec![command],
    );
    let project = common::make_project("chats-slash");

    let native = FakeEngine::new(vec![common::completed_step("ok")]);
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

    let unknown = svc
        .send(
            &chat,
            vec![Part::Text {
                text: "/nope".into(),
            }],
        )
        .await;
    assert!(
        matches!(unknown, Err(ServiceError::Invalid { .. })),
        "an unknown command must be Invalid, got {unknown:?}"
    );

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "/fix the bug".into(),
        }],
    )
    .await
    .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    let logged_text = history
        .iter()
        .find_map(|r| match &r.body {
            LogBody::Message { message, .. } if matches!(message.role, Role::User) => {
                message.parts.first().and_then(|p| {
                    if let Part::Text { text } = p {
                        Some(text.clone())
                    } else {
                        None
                    }
                })
            }
            _ => None,
        })
        .expect("user message logged");
    assert_eq!(
        logged_text, "/fix the bug",
        "the log must keep the typed text"
    );

    let command_name = history
        .iter()
        .find_map(|r| match &r.body {
            LogBody::TurnStarted { command, .. } => Some(command.clone()),
            _ => None,
        })
        .flatten();
    assert_eq!(command_name.as_deref(), Some("fix"));

    let inputs = native.inputs();
    let sent_text = inputs[0].history.iter().find_map(|m| {
        if matches!(m.role, Role::User) {
            m.parts.first()
        } else {
            None
        }
    });
    assert!(
        matches!(sent_text, Some(Part::Text { text }) if text == "Please fix: the bug"),
        "the engine must get the expanded text, got {sent_text:?}"
    );

    // Restart without the "fix" command: recovery falls back to the typed text.
    let settings_no_command =
        common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let native2 = FakeEngine::new(vec![common::completed_step("ok2")]);
    let native2_dyn = native2.clone() as Arc<dyn TurnEngine>;
    let claude2 = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings_no_command, &project, Vec::new(), Vec::new());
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
    svc2.send(
        &chat,
        vec![Part::Text {
            text: "continue".into(),
        }],
    )
    .await
    .expect("send");
    common::wait_for_turn_finished(&mut rx2).await;

    let inputs2 = native2.inputs();
    let old_part = inputs2[0]
        .history
        .iter()
        .find(|m| matches!(m.role, Role::User))
        .and_then(|m| m.parts.first());
    assert!(
        matches!(old_part, Some(Part::Text { text }) if text == "/fix the bug"),
        "an unknown-after-restart command must fall back to the typed text, got {old_part:?}"
    );
}

// 16. Changing the agent resolves the model for the new agent in the profile, subject to the
// same EngineChange rule as a profile switch.
#[tokio::test]
async fn agent_change_resolves_model_and_engine_change_rule() {
    let writer_agent = AgentDef {
        name: "writer".into(),
        mode: AgentMode::Primary,
        description: "writer".into(),
        disabled_tools: Vec::new(),
        spawnable_by: Vec::new(),
        prompt: "write".into(),
    };
    let agents = vec![common::lead_agent(), common::helper_agent(), writer_agent];
    let config = serde_json::json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": {
            "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null },
            "claude": { "kind": "claude-code", "program": "claude" },
        },
        "profiles": {
            "test": {
                "default": { "model": "fake/model-a", "variant": null },
                "agents": {
                    "helper": { "model": "claude/model-b", "variant": null },
                    "writer": { "model": "fake/model-c", "variant": null },
                },
                "extraModels": [],
            },
        },
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("chats-agent-change");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    // "helper" resolves to a different engine (Claude Code): refused.
    let result = svc
        .update(
            &chat,
            ChatChange::Agent {
                agent: "helper".into(),
            },
        )
        .await;
    assert!(
        matches!(result, Err(ServiceError::EngineChange)),
        "got {result:?}"
    );
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.agent, "lead", "a refused change must not apply");

    // "writer" stays on the same (Native) engine but resolves its own override model.
    svc.update(
        &chat,
        ChatChange::Agent {
            agent: "writer".into(),
        },
    )
    .await
    .expect("same-engine agent change must succeed");
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.agent, "writer");
    assert_eq!(
        summary.model,
        gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-c".into()
        }
    );
}

// 17. After a restart a chat keeps its frozen prompt and tools, loaded from the blobs named in
// the Prompt record (not rebuilt).
#[tokio::test]
async fn recovery_reloads_frozen_prompt_from_blobs() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-prompt-reload");
    let (base, _fakes) = common::make_deps_with_fakes(
        settings.clone(),
        &project,
        vec![common::completed_step("ok")],
        Vec::new(),
    );
    let store = base.store.clone();
    let svc = ChatService::new(base).expect("constructs");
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

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    assert!(
        history
            .iter()
            .any(|r| matches!(r.body, LogBody::Prompt { .. })),
        "a prompt record must exist"
    );

    let (base2, _fakes2) = common::make_deps_with_fakes(
        settings.clone(),
        &project,
        vec![common::completed_step("ok2")],
        Vec::new(),
    );
    let deps2 = ChatDeps {
        store: store.clone(),
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    let (_, mut rx2) = svc2.subscribe(&chat, 10).await.expect("subscribe");
    svc2.send(
        &chat,
        vec![Part::Text {
            text: "again".into(),
        }],
    )
    .await
    .expect("send");
    common::wait_for_turn_finished(&mut rx2).await;

    let history2 = svc2.history(&chat, u64::MAX, 100).await.unwrap();
    let prompt_records = history2
        .iter()
        .filter(|r| matches!(r.body, LogBody::Prompt { .. }))
        .count();
    assert_eq!(
        prompt_records, 1,
        "the frozen prompt must be loaded from blobs after a restart, not rebuilt"
    );
}

// 18. subscribe() must not lose (or duplicate) a record written concurrently: a record is
// either fully in the snapshot or only ever arrives through the paired receiver.
#[tokio::test]
async fn subscribe_does_not_lose_or_duplicate_concurrent_records() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-subscribe-race");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let chat = svc.create(new).await.expect("create");

    let svc_writer = svc.clone();
    let chat_writer = chat.clone();
    let writer = tokio::spawn(async move {
        for i in 0..300 {
            svc_writer.notice(&chat_writer, format!("n{i}"));
            if i % 5 == 0 {
                tokio::task::yield_now().await;
            }
        }
    });

    for _ in 0..300 {
        let (snap, mut rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
        let max_seq_in_snapshot = snap.records.iter().map(|r| r.seq).max();
        let mut drained = 0;
        while let Ok(ChatPush::Record { record }) = rx.try_recv() {
            if let Some(max) = max_seq_in_snapshot {
                assert!(
                    record.seq > max,
                    "pushed record seq {} duplicates or predates the snapshot (max {max})",
                    record.seq
                );
            }
            drained += 1;
            if drained > 50 {
                break;
            }
        }
        tokio::task::yield_now().await;
    }
    writer.await.unwrap();

    let (final_snap, _rx) = svc.subscribe(&chat, 10_000).await.expect("final subscribe");
    let seqs: Vec<u64> = final_snap.records.iter().map(|r| r.seq).collect();
    for window in seqs.windows(2) {
        assert_eq!(
            window[1],
            window[0] + 1,
            "no record may be lost: the log must have no gaps"
        );
    }
    let notice_count = final_snap
        .records
        .iter()
        .filter(|r| matches!(r.body, LogBody::Notice { .. }))
        .count();
    assert_eq!(
        notice_count, 300,
        "every appended notice must be present exactly once"
    );
}

struct CancelSignalEngine {
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    cancelled_tx: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait::async_trait]
impl TurnEngine for CancelSignalEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        _events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        if let Some(tx) = self.started.lock().await.take() {
            let _ = tx.send(());
        }
        cancel.cancelled().await;
        if let Some(tx) = self.cancelled_tx.lock().await.take() {
            let _ = tx.send(());
        }
        TurnOutcome::Cancelled
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

// 19. delete() cancels a running turn, deletes the sub-agent chats and sends
// WorkerRequest::EndChat for each.
#[tokio::test]
async fn delete_cancels_turn_and_cascades_to_subagents() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("chats-delete-cascade");

    let (started_tx, started_rx) = oneshot::channel();
    let (cancelled_tx, cancelled_rx) = oneshot::channel();
    let engine = Arc::new(CancelSignalEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        cancelled_tx: tokio::sync::Mutex::new(Some(cancelled_tx)),
    });
    let native = engine as Arc<dyn TurnEngine>;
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
                outcome: common::empty_hook_outcome(),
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
        projects: fake_projects.clone(),
        gateway,
        attention,
        engines: Engines { native, claude },
        models,
    };
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let root = svc.create(new).await.expect("create");

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();

    let svc_sub = svc.clone();
    let ctx_sub = ctx.clone();
    let sub_fut = tokio::spawn(async move {
        svc_sub
            .run_subagent(
                &ctx_sub,
                SpawnAgent {
                    agent: "helper".into(),
                    task: "long".into(),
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

    started_rx.await.expect("sub-agent turn started");
    svc.delete(&root).await.expect("delete");
    cancelled_rx
        .await
        .expect("the sub-agent's turn must have been cancelled by delete()");

    let report = sub_fut
        .await
        .unwrap()
        .expect("run_subagent still returns a report");
    assert_eq!(report.status, ToolStatus::Cancelled);

    assert!(
        matches!(
            svc.history(&root, u64::MAX, 10).await,
            Err(ServiceError::NotFound)
        ),
        "the root chat must be gone"
    );
    assert!(
        matches!(
            svc.history(&report.chat, u64::MAX, 10).await,
            Err(ServiceError::NotFound)
        ),
        "the sub-agent chat must be gone too"
    );

    let requests = fake_projects.requests();
    let end_chat_ids: Vec<_> = requests
        .iter()
        .filter_map(|r| {
            if let WorkerRequest::EndChat { chat } = r {
                Some(chat.clone())
            } else {
                None
            }
        })
        .collect();
    assert!(
        end_chat_ids.contains(&root),
        "EndChat must be sent for the root chat"
    );
    assert!(
        end_chat_ids.contains(&report.chat),
        "EndChat must be sent for the sub-agent chat"
    );
}

struct SlowEngine {
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    release: tokio::sync::Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl TurnEngine for SlowEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        if let Some(tx) = self.started.lock().await.take() {
            let _ = tx.send(());
        }
        // Deliberately ignores cancellation, so this test exercises shutdown()'s own bounded
        // wait rather than cancellation ending the turn early.
        if let Some(release) = self.release.lock().await.take() {
            let _ = release.await;
        }
        let _ = events.send(common::committed_assistant("done")).await;
        TurnOutcome::Completed
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

// 20. shutdown() waits (bounded) until running turns have written TurnFinished.
#[tokio::test]
async fn shutdown_waits_for_running_turns() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-shutdown-wait");
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let engine = Arc::new(SlowEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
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
    started_rx.await.expect("turn started");

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = release_tx.send(());
    });

    let began = tokio::time::Instant::now();
    svc.shutdown().await;
    let elapsed = began.elapsed();
    assert!(
        elapsed >= Duration::from_millis(250),
        "shutdown must wait for the running turn, only waited {elapsed:?}"
    );

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.queued, 0);
}

struct ComposedEngine {
    first: tokio::sync::Mutex<Option<Arc<SlowEngine>>>,
    rest: Arc<FakeEngine>,
}

#[async_trait::async_trait]
impl TurnEngine for ComposedEngine {
    async fn run_turn(
        &self,
        input: TurnInput,
        gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        let first = self.first.lock().await.take();
        if let Some(slow) = first {
            return slow.run_turn(input, gateway, events, cancel).await;
        }
        self.rest.run_turn(input, gateway, events, cancel).await
    }

    async fn compact(
        &self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        self.rest.compact(input, cancel).await
    }
}

// 21. run_subagent fails at once above limits.max_parallel_agents (never queues); a resumed
// sub-agent follows the same model rules; a failed one reports its error text to the parent.
#[tokio::test]
async fn run_subagent_limit_resume_and_failure_text() {
    let agents = vec![common::lead_agent(), common::helper_agent()];
    let config = serde_json::json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": ["fake/model-b"] } },
        "limits": { "maxParallelAgents": 1 },
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("chats-subagent-limit");

    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let slow = Arc::new(SlowEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
    });
    let rest = FakeEngine::new(vec![
        common::completed_step("resumed done"),
        EngineStep {
            calls: Vec::new(),
            events: Vec::new(),
            outcome: TurnOutcome::Failed {
                message: "sub failed".into(),
            },
        },
    ]);
    let composed = Arc::new(ComposedEngine {
        first: tokio::sync::Mutex::new(Some(slow)),
        rest: rest.clone(),
    });
    let native = composed as Arc<dyn TurnEngine>;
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
    let root = svc.create(new).await.expect("create");
    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();

    let svc1 = svc.clone();
    let ctx1 = ctx.clone();
    let fut1 = tokio::spawn(async move {
        svc1.run_subagent(
            &ctx1,
            SpawnAgent {
                agent: "helper".into(),
                task: "long".into(),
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
    started_rx.await.expect("first sub-agent started");

    let second = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "too many".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(second, Err(ServiceError::Busy)),
        "above max_parallel_agents must fail at once, got {second:?}"
    );

    release_tx.send(()).unwrap();
    let first_report = fut1.await.unwrap().expect("first sub-agent completes");
    assert_eq!(first_report.status, ToolStatus::Ok);

    let resumed = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "continue".into(),
                activity: None,
                chat_id: Some(first_report.chat.clone()),
                model: Some(gakode_core::config::ModelRef {
                    provider: "fake".into(),
                    model: "model-b".into(),
                }),
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("resume runs");
    assert_eq!(resumed.chat, first_report.chat);
    assert_eq!(resumed.text, "resumed done");
    let summaries = svc.watch().borrow().clone();
    let sub_summary = summaries
        .iter()
        .find(|s| s.id == first_report.chat)
        .unwrap();
    assert_eq!(
        sub_summary.model,
        gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-b".into()
        }
    );

    let failed = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "fail".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("run_subagent itself succeeds even though the turn fails");
    assert_eq!(failed.status, ToolStatus::Error);
    assert_eq!(failed.text, "sub failed");
}

#[tokio::test]
async fn run_subagent_limit_counts_children_not_running_primary() {
    let agents = vec![common::lead_agent(), common::helper_agent()];
    let config = serde_json::json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] } },
        "limits": { "maxParallelAgents": 1 },
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("chats-subagent-limit-running-primary");

    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let slow = Arc::new(SlowEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
    });
    let rest = FakeEngine::new(vec![common::completed_step("child done")]);
    let composed = Arc::new(ComposedEngine {
        first: tokio::sync::Mutex::new(Some(slow)),
        rest,
    });
    let native = composed as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");

    let root = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");
    svc.send(
        &root,
        vec![Part::Text {
            text: "keep running".into(),
        }],
    )
    .await
    .expect("send root");
    started_rx.await.expect("root turn started");

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();

    let report = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "child".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("one child should still run while the primary is running");
    assert_eq!(report.status, ToolStatus::Ok);

    release_tx.send(()).unwrap();
}

#[tokio::test]
async fn resumed_subagent_rejects_profile_mismatch() {
    let agents = vec![common::lead_agent(), common::helper_agent()];
    let config = serde_json::json!({
        "defaultAgent": "lead",
        "defaultProfile": "p1",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": {
            "p1": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] },
            "p2": { "default": { "model": "fake/model-b", "variant": null }, "agents": {}, "extraModels": ["fake/model-a"] }
        }
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("chats-subagent-resume-mismatch");
    let deps = common::make_deps(
        settings.clone(),
        &project,
        vec![
            common::completed_step("first"),
            common::completed_step("second"),
        ],
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");

    let root = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("p1".into()),
            title: None,
        })
        .await
        .expect("create");

    let cur = settings.current();
    let mut ctx = test_ctx(cur.clone(), "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "p1".into();

    let first = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "first".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("first subagent run");

    svc.update(
        &root,
        ChatChange::Profile {
            profile: "p2".into(),
        },
    )
    .await
    .expect("parent switches profile");

    ctx.settings = cur;
    ctx.profile = "p2".into();
    let resumed = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "resume".into(),
                activity: None,
                chat_id: Some(first.chat),
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(resumed, Err(ServiceError::Invalid { .. })),
        "resumed child with a stale profile must be rejected, got {resumed:?}"
    );
}

struct CancelledResumeEngine {
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    first_done: tokio::sync::Mutex<bool>,
}

#[async_trait::async_trait]
impl TurnEngine for CancelledResumeEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        let mut first_done = self.first_done.lock().await;
        if !*first_done {
            *first_done = true;
            drop(first_done);
            let _ = events
                .send(common::committed_assistant("first answer"))
                .await;
            return TurnOutcome::Completed;
        }
        drop(first_done);
        if let Some(tx) = self.started.lock().await.take() {
            let _ = tx.send(());
        }
        cancel.cancelled().await;
        TurnOutcome::Cancelled
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

#[tokio::test]
async fn resumed_subagent_cancelled_report_does_not_reuse_previous_turn_text() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("chats-subagent-cancelled-report");
    let (started_tx, started_rx) = oneshot::channel();
    let engine = Arc::new(CancelledResumeEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        first_done: tokio::sync::Mutex::new(false),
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

    let root = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();

    let first = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "first".into(),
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

    let token = CancellationToken::new();
    let svc2 = svc.clone();
    let ctx2 = ctx.clone();
    let chat_id = first.chat.clone();
    let token2 = token.clone();
    let resumed = tokio::spawn(async move {
        svc2.run_subagent(
            &ctx2,
            SpawnAgent {
                agent: "helper".into(),
                task: "resume".into(),
                activity: None,
                chat_id: Some(chat_id),
                model: None,
                variant: None,
                call: None,
            },
            token2,
        )
        .await
    });

    started_rx.await.expect("resumed run started");
    token.cancel();
    let cancelled = resumed.await.unwrap().expect("resumed report");
    assert_eq!(cancelled.status, ToolStatus::Cancelled);
    assert_eq!(
        cancelled.text, "",
        "a cancelled resumed run must not report text from a previous turn"
    );
}

#[tokio::test]
async fn run_subagent_busy_preserves_existing_child_and_avoids_new_records() {
    let agents = vec![common::lead_agent(), common::helper_agent()];
    let config = serde_json::json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": ["fake/model-b"] } },
        "limits": { "maxParallelAgents": 1 },
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("chats-subagent-busy-no-mutate");

    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let slow = Arc::new(SlowEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
    });
    let rest = FakeEngine::new(vec![common::completed_step("done")]);
    let native = Arc::new(ComposedEngine {
        first: tokio::sync::Mutex::new(Some(slow)),
        rest,
    }) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");

    let root = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();

    let svc2 = svc.clone();
    let ctx2 = ctx.clone();
    let first = tokio::spawn(async move {
        svc2.run_subagent(
            &ctx2,
            SpawnAgent {
                agent: "helper".into(),
                task: "long".into(),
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
    started_rx.await.expect("first started");

    let mut child_id = None;
    for _ in 0..20 {
        child_id = svc
            .watch()
            .borrow()
            .iter()
            .find(|s| s.parent == Some(root.clone()))
            .map(|s| s.id.clone());
        if child_id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let child_id = child_id.expect("child chat visible");

    let resumed = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "resume".into(),
                activity: None,
                chat_id: Some(child_id.clone()),
                model: Some(gakode_core::config::ModelRef {
                    provider: "fake".into(),
                    model: "model-b".into(),
                }),
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(resumed, Err(ServiceError::Busy)),
        "got {resumed:?}"
    );

    let before_count = svc
        .watch()
        .borrow()
        .iter()
        .filter(|s| s.parent == Some(root.clone()))
        .count();
    let extra = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "extra".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(extra, Err(ServiceError::Busy)), "got {extra:?}");
    let after_count = svc
        .watch()
        .borrow()
        .iter()
        .filter(|s| s.parent == Some(root.clone()))
        .count();
    assert_eq!(
        after_count, before_count,
        "no phantom child chat must be created"
    );

    let child_summary = svc
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == child_id)
        .cloned()
        .expect("child summary present");
    assert_eq!(
        child_summary.model,
        gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-a".into(),
        },
        "Busy resumed call must not mutate the running child model"
    );

    release_tx.send(()).unwrap();
    let report = first.await.unwrap().expect("first report");
    assert_eq!(report.status, ToolStatus::Ok);
}

#[tokio::test]
async fn subagent_capacity_is_released_when_waiter_drops_after_child_completion() {
    let agents = vec![common::lead_agent(), common::helper_agent()];
    let config = serde_json::json!({
        "defaultAgent": "lead",
        "defaultProfile": "test",
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { "fake": { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": { "test": { "default": { "model": "fake/model-a", "variant": null }, "agents": {}, "extraModels": [] } },
        "limits": { "maxParallelAgents": 1 },
    });
    let settings = test_settings(config, agents);
    let project = common::make_project("chats-subagent-waiter-drop");

    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let slow = Arc::new(SlowEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
    });
    let rest = FakeEngine::new(vec![common::completed_step("second")]);
    let native = Arc::new(ComposedEngine {
        first: tokio::sync::Mutex::new(Some(slow)),
        rest,
    }) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");

    let root = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create");

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();

    let svc2 = svc.clone();
    let ctx2 = ctx.clone();
    let waiter = tokio::spawn(async move {
        svc2.run_subagent(
            &ctx2,
            SpawnAgent {
                agent: "helper".into(),
                task: "first".into(),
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
    tokio::time::timeout(Duration::from_secs(3), async {
        started_rx.await.expect("first child started");
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());

        let mut updates = svc.watch();
        let child_id = updates
            .borrow()
            .iter()
            .find(|s| s.parent.as_ref() == Some(&root))
            .expect("first child visible")
            .id
            .clone();
        release_tx.send(()).unwrap();
        updates.changed().await.unwrap();
        updates
            .wait_for(|list| {
                list.iter()
                    .any(|s| s.id == child_id && matches!(s.state, ChatState::Idle))
            })
            .await
            .unwrap();
    })
    .await
    .expect("first child should finish after its waiter is dropped");

    let second = tokio::time::timeout(
        Duration::from_secs(3),
        svc.run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "second".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        ),
    )
    .await
    .expect("second child should not be blocked by a dropped waiter")
    .expect("second child runs");
    assert_eq!(second.status, ToolStatus::Ok);
}

async fn bound_fixture_chat(svc: &ChatService, project: &ProjectSummary) -> ChatId {
    svc.create(NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    })
    .await
    .expect("create")
}

// `history()` returns a legitimate empty or single-record page when `before` genuinely
// selects zero or one record - never an error, which is reserved for an unsendable overflow.
#[tokio::test]
async fn history_zero_and_one_record_pages_are_not_errors() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-zero-one");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    let zero = svc.history(&chat, 0, 100).await.expect("zero-record page");
    assert!(
        zero.is_empty(),
        "before the first seq must be an empty page, not an error"
    );

    let one = svc.history(&chat, 1, 100).await.expect("one-record page");
    assert_eq!(one.len(), 1, "exactly the ChatCreated record");
    assert_eq!(one[0].seq, 0);

    let (snapshot, _rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
    assert_eq!(
        snapshot.records.len(),
        1,
        "only the ChatCreated record exists yet"
    );
    assert!(snapshot.more_before.is_none());
}

// After the count cap, the longest contiguous newest suffix whose own JSON array bytes -
// punctuation included - fit 8 MiB is kept; the one record that would cross it is dropped
// (never a non-contiguous older one kept instead), and `more_before` points at the oldest
// record actually kept.
#[tokio::test]
async fn subscribe_keeps_the_longest_newest_suffix_under_the_8mib_array_budget() {
    const RECORDS_BUDGET: usize = 8 * 1024 * 1024; // mirrors service.rs's private budget

    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-array-budget");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    svc.notice(&chat, "x".repeat(50_000));
    let probe = svc.history(&chat, u64::MAX, 10).await.expect("probe page");
    let probe_record = probe
        .iter()
        .find(|r| matches!(r.body, LogBody::Notice { .. }))
        .expect("probe notice present")
        .clone();
    let record_bytes = serde_json::to_vec(&probe_record).unwrap().len();

    // Largest k same-size records whose own "[...]" bytes still fit the budget.
    let k_max = (RECORDS_BUDGET - 1) / (record_bytes + 1);
    assert!(k_max >= 2, "fixture too coarse to exercise the boundary");

    // One notice already exists; add enough more same-size ones to cross the budget by
    // exactly one record.
    for _ in 0..k_max {
        svc.notice(&chat, "x".repeat(50_000));
    }

    let (snapshot, _rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
    assert_eq!(
        snapshot.records.len(),
        k_max,
        "the oldest notice beyond the budget must be dropped, the newest ones kept"
    );
    for window in snapshot.records.windows(2) {
        assert_eq!(
            window[1].seq,
            window[0].seq + 1,
            "kept records must stay contiguous"
        );
    }
    assert_eq!(
        snapshot.more_before,
        Some(snapshot.records[0].seq),
        "more_before must be the first kept seq, since older rows still exist"
    );
    let array_bytes = serde_json::to_vec(&snapshot.records).unwrap().len();
    assert!(
        array_bytes <= RECORDS_BUDGET,
        "the kept suffix's own array bytes must fit the budget, got {array_bytes}"
    );
}

// A single record that alone exceeds the 8 MiB array budget is still delivered alone, as
// long as the real response - this one record, with its snapshot metadata and protocol
// envelope - fits inside MAX_FRAME with the 64 KiB envelope reserve.
#[tokio::test]
async fn subscribe_includes_one_oversized_record_alone_when_the_frame_allows_it() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-single-oversized");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    // ~9 MiB of text: over the 8 MiB array budget, comfortably under the frame.
    svc.notice(&chat, "x".repeat(9 * 1024 * 1024));

    let (snapshot, _rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
    assert_eq!(
        snapshot.records.len(),
        1,
        "the oversized record alone, nothing else"
    );
    assert!(matches!(snapshot.records[0].body, LogBody::Notice { .. }));

    let bytes = serde_json::to_vec(&ServerFrame::Push {
        push: Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Reset {
                snapshot: snapshot.clone(),
            },
        },
    })
    .unwrap();
    assert!(
        bytes.len() <= gakode_core::MAX_FRAME,
        "the real wire envelope for this page must still fit MAX_FRAME, got {} bytes",
        bytes.len()
    );
}

// A record too large for any page - its own wire response cannot fit MAX_FRAME even
// alone - fails with the existing Invalid error. It must never come back as an empty page
// pretending there was nothing to show, and the log itself must stay untouched.
#[tokio::test]
async fn subscribe_and_history_reject_a_record_too_large_for_any_frame() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-too-large");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let store = deps.store.clone();
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    // ~17 MiB of text: larger than MAX_FRAME itself even before any envelope overhead.
    svc.notice(&chat, "x".repeat(17 * 1024 * 1024));

    assert!(
        matches!(
            svc.subscribe(&chat, 10_000).await,
            Err(ServiceError::Invalid { .. })
        ),
        "an unsendable record must fail subscribe(), not disguise itself as an empty page"
    );
    assert!(
        matches!(
            svc.history(&chat, u64::MAX, 10).await,
            Err(ServiceError::Invalid { .. })
        ),
        "the same record must fail history() too"
    );

    let stored = store.read(&chat).expect("store read");
    assert_eq!(
        stored.len(),
        2,
        "the log itself keeps both records - the oversized one must never be trimmed from it"
    );
}

struct StallAfterTextEngine {
    text: String,
    release: tokio::sync::Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl TurnEngine for StallAfterTextEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        let _ = events
            .send(TurnEvent::TextDelta {
                text: self.text.clone(),
            })
            .await;
        if let Some(release) = self.release.lock().await.take() {
            let _ = release.await;
        }
        TurnOutcome::Completed
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

async fn wait_for_responding(svc: &ChatService, chat: &ChatId) {
    let chat = chat.clone();
    svc.watch()
        .wait_for(|list| {
            list.iter()
                .any(|s| s.id == chat && matches!(s.state, ChatState::Responding))
        })
        .await
        .unwrap();
}

// The snapshot's live text and summary count towards the frame on every page, not just an
// oversized one - large live output alone can already exceed the frame.
#[tokio::test]
async fn subscribe_returns_invalid_when_live_metadata_alone_exceeds_the_frame() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-metadata-invalid");
    let (release_tx, release_rx) = oneshot::channel();
    let engine = Arc::new(StallAfterTextEngine {
        text: "x".repeat(17 * 1024 * 1024),
        release: tokio::sync::Mutex::new(Some(release_rx)),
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
    let chat = bound_fixture_chat(&svc, &project).await;

    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    wait_for_responding(&svc, &chat).await;

    assert!(
        matches!(
            svc.subscribe(&chat, 10_000).await,
            Err(ServiceError::Invalid { .. })
        ),
        "live metadata alone bigger than the frame must fail, not silently drop to an empty page"
    );

    release_tx.send(()).unwrap();
}

// Even when the records themselves would fit the 8 MiB array budget on their own, the
// snapshot's metadata (here, large live text) still eats into the frame budget, so fewer of
// them may ultimately be kept.
#[tokio::test]
async fn subscribe_accounts_for_live_metadata_size_on_an_otherwise_normal_page() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-metadata-trim");
    let (release_tx, release_rx) = oneshot::channel();
    let engine = Arc::new(StallAfterTextEngine {
        text: "y".repeat(12_000_000),
        release: tokio::sync::Mutex::new(Some(release_rx)),
    });
    let native = engine as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    // 10 notices of 700_000 bytes each serialize to ~7 MiB as an array on their own - well
    // inside the plain 8 MiB array budget - but 12 MiB of live text sharing the same frame
    // leaves under 5 MiB for them, forcing several out.
    const NOTICE_COUNT: usize = 10;
    for _ in 0..NOTICE_COUNT {
        svc.notice(&chat, "z".repeat(700_000));
    }

    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    wait_for_responding(&svc, &chat).await;

    let total = store.read(&chat).expect("store read").len();
    let (snapshot, _rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
    assert_eq!(snapshot.live_text.len(), 12_000_000);
    assert!(
        snapshot.records.len() < total,
        "~7 MiB of notices alone would fit the plain 8 MiB array budget; the 12 MiB of live \
         text sharing the same frame must still force some records out, got {} kept of {total} \
         stored",
        snapshot.records.len()
    );

    let bytes = serde_json::to_vec(&ServerFrame::Push {
        push: Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Reset {
                snapshot: snapshot.clone(),
            },
        },
    })
    .unwrap();
    assert!(bytes.len() <= gakode_core::MAX_FRAME);

    release_tx.send(()).unwrap();
}

// Walking history() pages backwards from the newest `before` cursor must reconstruct every
// seq exactly once, even though each page is capped by the 8 MiB array budget rather than a
// fixed record count.
#[tokio::test]
async fn history_pages_concatenate_into_the_full_seq_range_without_loss_or_duplication() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-walk");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let store = deps.store.clone();
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    const NOTICE_COUNT: usize = 40;
    for i in 0..NOTICE_COUNT {
        svc.notice(&chat, format!("{i}:{}", "w".repeat(400_000)));
    }

    let expected: std::collections::BTreeSet<u64> = store
        .read(&chat)
        .expect("store read")
        .iter()
        .map(|r| r.seq)
        .collect();
    assert_eq!(
        expected.len(),
        NOTICE_COUNT + 1,
        "ChatCreated plus every notice"
    );

    let mut collected: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    let mut before = u64::MAX;
    let mut pages = 0;
    loop {
        let page = svc.history(&chat, before, usize::MAX).await.expect("page");
        if page.is_empty() {
            break;
        }
        for r in &page {
            assert!(
                collected.insert(r.seq),
                "seq {} must not be returned by two different pages",
                r.seq
            );
        }
        before = page[0].seq;
        pages += 1;
        assert!(pages < 1_000, "the walk is not converging");
    }
    assert!(
        pages > 1,
        "the fixture must actually need more than one page"
    );
    assert_eq!(
        collected, expected,
        "every seq must be reconstructed exactly once"
    );
}

// Verified against the real wire envelopes (not an internal approximation): a boundary page
// from both subscribe() and history() must still fit MAX_FRAME.
#[tokio::test]
async fn subscribe_and_history_pages_fit_max_frame_in_their_real_wire_envelopes() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-real-envelopes");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;

    for _ in 0..20 {
        svc.notice(&chat, "x".repeat(600_000));
    }

    let (snapshot, _rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
    let push_bytes = serde_json::to_vec(&ServerFrame::Push {
        push: Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Reset {
                snapshot: snapshot.clone(),
            },
        },
    })
    .unwrap();
    assert!(
        push_bytes.len() <= gakode_core::MAX_FRAME,
        "watch push must fit MAX_FRAME, got {}",
        push_bytes.len()
    );

    let records = svc.history(&chat, u64::MAX, 10_000).await.expect("history");
    let response_bytes = serde_json::to_vec(&ServerFrame::Response {
        id: 42,
        result: ClientResult::Ok {
            value: ClientResponse::Records { records },
        },
    })
    .unwrap();
    assert!(
        response_bytes.len() <= gakode_core::MAX_FRAME,
        "history response must fit MAX_FRAME, got {}",
        response_bytes.len()
    );
}

fn drain_record_seqs(rx: &mut tokio::sync::broadcast::Receiver<ChatPush>) -> Vec<u64> {
    let mut seqs = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(ChatPush::Record { record }) => seqs.push(record.seq),
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => return seqs,
            Err(e) => panic!("the receiver must not lag or close: {e}"),
        }
    }
}

// The byte-budget trim must stay race-free against appends that land while subscribe() is
// reading the log, on both sides of the read itself: older pages, the snapshot and the
// receiver together hold every record exactly once, in order.
#[tokio::test]
async fn subscribe_bound_stays_consistent_during_concurrent_appends_near_the_budget() {
    const NOTICE_BYTES: usize = 500_000; // 16 of these fit the 8 MiB array budget, 17 do not
    const PRELOADED: u64 = 15;
    const ROUNDS: u64 = 3;

    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-bound-concurrent");
    let store = common::HookedStore::new(MemoryStore::new());
    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let svc = ChatService::new(deps).expect("constructs");
    let chat = bound_fixture_chat(&svc, &project).await;
    for _ in 0..PRELOADED {
        svc.notice(&chat, "q".repeat(NOTICE_BYTES));
    }

    let mut appended = PRELOADED + 1; // ChatCreated has seq 0
    let mut trimmed = Vec::new();
    for _ in 0..ROUNDS {
        let before_read = {
            let (svc, chat) = (svc.clone(), chat.clone());
            move || {
                svc.notice(&chat, "q".repeat(NOTICE_BYTES));
                svc.notice(&chat, "q".repeat(NOTICE_BYTES));
            }
        };
        let after_read = {
            let (svc, chat) = (svc.clone(), chat.clone());
            move || svc.notice(&chat, "q".repeat(NOTICE_BYTES))
        };
        store.hook_next_read(before_read, after_read);

        let (snapshot, mut rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
        let snapshot_end = appended;
        appended += 3;

        for window in snapshot.records.windows(2) {
            assert_eq!(
                window[1].seq,
                window[0].seq + 1,
                "kept records must stay contiguous"
            );
        }
        let array_bytes = serde_json::to_vec(&snapshot.records).unwrap().len();
        assert!(
            array_bytes <= 8 * 1024 * 1024,
            "kept suffix must respect the array budget, got {array_bytes}"
        );

        let snapshot_seqs: Vec<u64> = snapshot.records.iter().map(|r| r.seq).collect();
        let more_before = snapshot.more_before;
        let envelope = serde_json::to_vec(&ServerFrame::Push {
            push: Push::Chat {
                chat: chat.clone(),
                item: ChatPush::Reset { snapshot },
            },
        })
        .unwrap();
        assert!(
            envelope.len() <= gakode_core::MAX_FRAME,
            "real envelope must fit MAX_FRAME"
        );

        let pushed = drain_record_seqs(&mut rx);
        assert_eq!(
            pushed,
            (snapshot_end..appended).collect::<Vec<_>>(),
            "every record appended during the read must be pushed exactly once"
        );
        let mut seen: Vec<u64> = match more_before {
            Some(before) => {
                let older = svc.history(&chat, before, 10_000).await.expect("history");
                older.iter().map(|r| r.seq).collect()
            }
            None => Vec::new(),
        };
        seen.extend(snapshot_seqs);
        seen.extend(pushed);
        assert_eq!(
            seen,
            (0..appended).collect::<Vec<_>>(),
            "older page, snapshot and pushes must cover everything appended exactly once"
        );
        trimmed.push(more_before.is_some());
    }
    assert_eq!(
        trimmed,
        [false, true, true],
        "the rounds must cover both sides of the budget"
    );
}

// The same rule at the moment subscribe() captures its boundary: here that competes with an
// append on another thread which already wrote to the store but has not been pushed yet. The
// large record makes the time between those two steps long enough to observe.
#[tokio::test]
async fn subscribe_racing_an_unfinished_append_sees_the_record_exactly_once() {
    const ROUNDS: usize = 10;

    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-subscribe-parallel");
    let store = common::HookedStore::new(MemoryStore::new());
    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let svc = ChatService::new(deps).expect("constructs");

    for _ in 0..ROUNDS {
        let chat = bound_fixture_chat(&svc, &project).await;
        let appending = Arc::new(std::sync::Barrier::new(2));
        let entered = appending.clone();
        store.hook_next_append(move || {
            entered.wait();
        });
        let writer = {
            let (svc, chat) = (svc.clone(), chat.clone());
            std::thread::spawn(move || svc.notice(&chat, "n".repeat(2 * 1024 * 1024)))
        };
        appending.wait();
        let (snapshot, mut rx) = svc.subscribe(&chat, 10_000).await.expect("subscribe");
        writer.join().unwrap();

        let mut seen: Vec<u64> = snapshot.records.iter().map(|r| r.seq).collect();
        seen.extend(drain_record_seqs(&mut rx));
        assert_eq!(
            seen,
            [0, 1],
            "snapshot and pushes must cover everything appended exactly once"
        );
    }
}

async fn lifecycle_fixture_chat(svc: &ChatService, project: &ProjectSummary) -> ChatId {
    svc.create(NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    })
    .await
    .expect("create")
}

// Deleting a root chat cascades to its sub-agent chats, captures one ticket for the project
// before any EndChat call, and - once the project has no chat left at all - claims exactly
// one idle stop for it. An unrelated project with its own chat is left untouched.
#[tokio::test]
async fn delete_cascade_claims_one_stop_for_project_a_and_leaves_project_b_untouched() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project_a = common::make_project("chats-lifecycle-a");
    let project_b = common::make_project("chats-lifecycle-b");
    let projects = common::LifecycleProjects::new(vec![project_a.clone(), project_b.clone()]);
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects.clone() as Arc<dyn Projects>,
        Vec::new(),
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");

    let root_a = lifecycle_fixture_chat(&svc, &project_a).await;
    let chat_b = lifecycle_fixture_chat(&svc, &project_b).await;

    let cur = settings.current();
    let mut ctx = test_ctx(cur, "lead");
    ctx.project = project_a.id.clone();
    ctx.chat = root_a.clone();
    ctx.root_chat = root_a.clone();
    ctx.profile = "test".into();
    let sub_a = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "work".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("sub-agent completes");

    svc.delete(&root_a).await.expect("delete");

    let end_chat_ids = projects.end_chat_ids();
    assert!(end_chat_ids.contains(&root_a), "root a must be cleaned up");
    assert!(
        end_chat_ids.contains(&sub_a.chat),
        "the sub-agent chat must be cleaned up too"
    );
    assert!(
        !end_chat_ids.contains(&chat_b),
        "project b's chat must never be touched"
    );

    assert_eq!(
        projects.successful_claims(),
        1,
        "exactly one stop must be claimed"
    );
    let claims = projects.claims();
    assert!(
        claims.iter().all(|(id, _, _)| id == &project_a.id),
        "no claim may target project b, got {claims:?}"
    );

    assert!(
        matches!(
            svc.history(&root_a, u64::MAX, 10).await,
            Err(ServiceError::NotFound)
        ),
        "root a must be gone"
    );
    assert!(
        svc.history(&chat_b, u64::MAX, 10).await.is_ok(),
        "chat b must be untouched"
    );
}

// A surviving sibling chat in the same project must block the idle-stop claim entirely.
#[tokio::test]
async fn delete_with_a_surviving_sibling_requests_no_shutdown() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-lifecycle-sibling");
    let projects = common::LifecycleProjects::new(vec![project.clone()]);
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects.clone() as Arc<dyn Projects>,
        Vec::new(),
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");

    let chat_one = lifecycle_fixture_chat(&svc, &project).await;
    let chat_two = lifecycle_fixture_chat(&svc, &project).await;

    svc.delete(&chat_one).await.expect("delete");

    assert_eq!(projects.end_chat_ids(), vec![chat_one.clone()]);
    assert_eq!(
        projects.successful_claims(),
        0,
        "a surviving sibling must block any claim"
    );
    assert!(svc.history(&chat_two, u64::MAX, 10).await.is_ok());
}

// A failed or ambiguous EndChat reply must block the idle-stop claim just as reliably as a
// surviving chat does.
#[tokio::test]
async fn delete_with_a_failed_or_ambiguous_end_chat_requests_no_shutdown() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let failed_project = common::make_project("chats-lifecycle-failed");
    let ambiguous_project = common::make_project("chats-lifecycle-ambiguous");
    let projects =
        common::LifecycleProjects::new(vec![failed_project.clone(), ambiguous_project.clone()]);
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects.clone() as Arc<dyn Projects>,
        Vec::new(),
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");

    let failed_chat = lifecycle_fixture_chat(&svc, &failed_project).await;
    let ambiguous_chat = lifecycle_fixture_chat(&svc, &ambiguous_project).await;

    projects.set_end_chat_outcome(failed_chat.clone(), common::EndChatOutcome::Failed);
    projects.set_end_chat_outcome(ambiguous_chat.clone(), common::EndChatOutcome::Ambiguous);

    svc.delete(&failed_chat)
        .await
        .expect("delete still succeeds for the caller");
    svc.delete(&ambiguous_chat)
        .await
        .expect("delete still succeeds for the caller");

    assert_eq!(
        projects.successful_claims(),
        0,
        "neither a failed nor an ambiguous cleanup reply may trigger a shutdown claim"
    );
    assert!(
        matches!(
            svc.history(&failed_chat, u64::MAX, 10).await,
            Err(ServiceError::NotFound)
        ),
        "the chat is still considered deleted even though cleanup was not confirmed"
    );
    assert!(
        matches!(
            svc.history(&ambiguous_chat, u64::MAX, 10).await,
            Err(ServiceError::NotFound)
        ),
        "same for the ambiguous reply"
    );
}

// Deleting an already-deleted chat is a no-op that must never request a second shutdown.
#[tokio::test]
async fn duplicate_delete_is_a_no_op_and_claims_at_most_once() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-lifecycle-duplicate");
    let projects = common::LifecycleProjects::new(vec![project.clone()]);
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects.clone() as Arc<dyn Projects>,
        Vec::new(),
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");
    let chat = lifecycle_fixture_chat(&svc, &project).await;

    svc.delete(&chat).await.expect("first delete");
    svc.delete(&chat).await.expect("second delete is a no-op");

    assert_eq!(
        projects.end_chat_ids(),
        vec![chat.clone()],
        "EndChat must be sent only once"
    );
    assert_eq!(projects.successful_claims(), 1);
}

// Two deletes that each empty a project of its last chat must claim at most one idle stop
// for it, even when the first is still stuck mid-cleanup (synchronized via a barrier, not a
// sleep) while the second runs to completion.
#[tokio::test]
async fn simultaneous_deletion_of_both_last_chats_does_not_double_stop() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-lifecycle-simultaneous");
    let projects = common::LifecycleProjects::new(vec![project.clone()]);
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects.clone() as Arc<dyn Projects>,
        Vec::new(),
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");
    let chat_one = lifecycle_fixture_chat(&svc, &project).await;
    let chat_two = lifecycle_fixture_chat(&svc, &project).await;

    projects.gate_end_chat(chat_one.clone());

    let svc1 = svc.clone();
    let c1 = chat_one.clone();
    let first = tokio::spawn(async move { svc1.delete(&c1).await });
    projects.wait_for_gate().await;

    // chat_one is already removed from the chats map (removal happens before any EndChat
    // call), so by the time this second delete reaches its own survivor recheck, it finds
    // the project empty and claims the only successful stop.
    svc.delete(&chat_two).await.expect("second delete");
    assert_eq!(projects.successful_claims(), 1);

    projects.release_gate();
    first.await.unwrap().expect("first delete");

    assert_eq!(
        projects.successful_claims(),
        1,
        "the first delete's late, now-stale claim attempt must not succeed a second time"
    );
    let end_chat_ids = projects.end_chat_ids();
    assert!(end_chat_ids.contains(&chat_one));
    assert!(end_chat_ids.contains(&chat_two));
}

// A new sibling chat created while a delete's own cleanup is still in flight must be found by
// the final survivor recheck, cancelling the pending idle-stop claim.
#[tokio::test]
async fn new_sibling_created_during_cleanup_cancels_the_pending_stop() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats-lifecycle-new-sibling");
    let projects = common::LifecycleProjects::new(vec![project.clone()]);
    let deps = common::make_deps_with_projects(
        settings.clone(),
        projects.clone() as Arc<dyn Projects>,
        Vec::new(),
        Vec::new(),
    );
    let svc = ChatService::new(deps).expect("constructs");
    let chat = lifecycle_fixture_chat(&svc, &project).await;

    projects.gate_end_chat(chat.clone());

    let svc1 = svc.clone();
    let chat1 = chat.clone();
    let delete_fut = tokio::spawn(async move { svc1.delete(&chat1).await });
    projects.wait_for_gate().await;

    let sibling = lifecycle_fixture_chat(&svc, &project).await;
    projects.release_gate();

    delete_fut.await.unwrap().expect("delete");

    assert_eq!(
        projects.successful_claims(),
        0,
        "the new sibling must have been seen by the final survivor recheck"
    );
    assert!(
        svc.history(&sibling, u64::MAX, 10).await.is_ok(),
        "the sibling must still be usable"
    );
}
