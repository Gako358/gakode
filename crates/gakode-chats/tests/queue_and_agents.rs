mod common;

use std::sync::Arc;
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{CallId, ChatId};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const LIMIT: Duration = Duration::from_secs(3);

fn tool_call_event() -> TurnEvent {
    TurnEvent::Committed {
        message: Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall {
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "c".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                },
            }],
        },
    }
}

fn usage_event(tokens: u64) -> TurnEvent {
    TurnEvent::Usage {
        usage: Usage::default(),
        cost_usd: None,
        context_tokens: Some(tokens),
    }
}

async fn make_root(
    settings: Arc<SettingsHandle>,
    project: &ProjectSummary,
    native_turns: Vec<EngineStep>,
) -> (Arc<ChatService>, ToolCtx) {
    let deps = common::make_deps(settings.clone(), project, native_turns, Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let root = svc
        .create(NewChat {
            project: project.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .expect("create root");
    let mut ctx = test_ctx(settings.current(), "lead");
    ctx.project = project.id.clone();
    ctx.chat = root.clone();
    ctx.root_chat = root.clone();
    ctx.profile = "test".into();
    (svc, ctx)
}

#[tokio::test]
async fn stop_keeps_waiting_prompts_and_starts_the_next() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("queue-stop-keeps");
    let engine = common::PausingEngine::new();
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
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    svc.send(
        &chat,
        vec![Part::Text {
            text: "first".into(),
        }],
    )
    .await
    .expect("send first");
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("first turn started");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "second".into(),
        }],
    )
    .await
    .expect("send second");

    svc.stop(&chat).await.expect("stop");

    // The second (visible) prompt must still run, unlike cancel().
    engine.resume.notify_one();
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("second turn must start after stop");
    assert_eq!(engine.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    engine.resume.notify_one();
    common::wait_for_turn_finished(&mut rx).await;
}

#[tokio::test]
async fn take_queued_returns_all_parts_once() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("queue-take");
    let engine = common::PausingEngine::new();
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
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    svc.send(
        &chat,
        vec![Part::Text {
            text: "busy".into(),
        }],
    )
    .await
    .expect("send busy");
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("turn started");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "second".into(),
        }],
    )
    .await
    .expect("send second");

    let id = loop {
        match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
            ChatPush::Live {
                event: LiveEvent::Queue { items },
            } if !items.is_empty() => break items[0].id,
            _ => continue,
        }
    };

    let parts = svc.take_queued(&chat, id).await.expect("take_queued");
    assert_eq!(
        parts,
        vec![Part::Text {
            text: "second".into()
        }]
    );
    assert!(matches!(
        svc.take_queued(&chat, id).await,
        Err(ServiceError::NotFound)
    ));

    engine.resume.notify_one();
    common::wait_for_turn_finished(&mut rx).await;
}

#[tokio::test]
async fn context_bar_survives_between_prompts_for_an_ordinary_chat() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("context-survives");
    let engine = common::PausingEngine::new();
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
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    engine.set_committed(vec![usage_event(500)]);
    svc.send(
        &chat,
        vec![Part::Text {
            text: "first".into(),
        }],
    )
    .await
    .expect("send first");
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("first turn started");
    engine.resume.notify_one();
    common::wait_for_turn_finished(&mut rx).await;

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.context_tokens, Some(500));
    assert_eq!(summary.context_limit, Some(100_000));

    svc.send(
        &chat,
        vec![Part::Text {
            text: "second".into(),
        }],
    )
    .await
    .expect("send second");
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("second turn started");

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.context_tokens,
        Some(500),
        "an ordinary prompt must keep the last known context bar until new usage arrives"
    );
    assert_eq!(summary.context_limit, Some(100_000));

    engine.resume.notify_one();
    common::wait_for_turn_finished(&mut rx).await;
}

#[tokio::test]
async fn context_tokens_are_set_even_when_the_limit_is_unknown() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("context-no-cap");
    let step = EngineStep {
        calls: Vec::new(),
        events: vec![usage_event(300), common::committed_assistant("ok")],
        outcome: TurnOutcome::Completed,
    };
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, vec![step], Vec::new());
    let info = ModelInfo {
        model: gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-a".into(),
        },
        engine: EngineKind::Native,
        context_tokens: None,
        max_output_tokens: 4096,
        price: None,
        images: false,
    };
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let deps = ChatDeps { models, ..base };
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
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.context_tokens, Some(300));
    assert_eq!(summary.context_limit, None);
    assert_eq!(
        summary.context_percent, None,
        "percent still needs a known cap"
    );
}

#[tokio::test]
async fn subscribe_primes_queue_and_running_agents() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("queue-prime-running");
    let engine = common::PausingEngine::new();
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

    svc.send(
        &chat,
        vec![Part::Text {
            text: "busy".into(),
        }],
    )
    .await
    .expect("send busy");
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("turn started");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "queued-one".into(),
        }],
    )
    .await
    .expect("send queued");

    let call = CallId::new();
    let sub_chat = ChatId::new();
    svc.publish(
        &chat,
        LiveEvent::AgentStarted {
            call: call.clone(),
            chat: sub_chat.clone(),
        },
    );

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    let items = match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::Queue { items },
        } => items,
        other => panic!("expected a primed Queue event, got {other:?}"),
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].text, "queued-one");

    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::AgentStarted { call: c, chat: sc },
        } => {
            assert_eq!(c, call);
            assert_eq!(sc, sub_chat);
        }
        other => panic!("expected a primed AgentStarted event, got {other:?}"),
    }
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::AgentProgress { call: c, steps, .. },
        } => {
            assert_eq!(c, call);
            assert_eq!(steps, 0, "a just-started agent has no steps yet");
        }
        other => panic!("expected a primed AgentProgress event, got {other:?}"),
    }

    engine.resume.notify_one();
    common::wait_for_turn_finished(&mut rx).await;
}

#[tokio::test]
async fn a_primed_prompt_is_cleared_when_its_turn_starts() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("queue-prime-clear");
    let engine = common::PausingEngine::new();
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

    svc.send(
        &chat,
        vec![Part::Text {
            text: "busy".into(),
        }],
    )
    .await
    .expect("send busy");
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("turn started");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "queued-one".into(),
        }],
    )
    .await
    .expect("send queued");

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::Queue { items },
        } => assert_eq!(items.len(), 1),
        other => panic!("expected a primed Queue event, got {other:?}"),
    }

    engine.resume.notify_one();
    timeout(LIMIT, engine.entered.notified())
        .await
        .expect("the queued prompt must start its own turn");

    loop {
        match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
            ChatPush::Live {
                event: LiveEvent::Queue { items },
            } => {
                assert!(
                    items.is_empty(),
                    "the primed prompt must be cleared once its turn starts"
                );
                break;
            }
            _ => continue,
        }
    }

    engine.resume.notify_one();
    common::wait_for_turn_finished(&mut rx).await;
}

#[tokio::test]
async fn subscribe_primes_finished_agents_with_their_progress() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("queue-prime-finished");
    let (svc, _ctx) = make_root(settings, &project, Vec::new()).await;
    let chat = svc.watch().borrow()[0].id.clone();

    let call = CallId::new();
    let sub_chat = ChatId::new();
    svc.publish(
        &chat,
        LiveEvent::AgentStarted {
            call: call.clone(),
            chat: sub_chat.clone(),
        },
    );
    svc.publish(
        &chat,
        LiveEvent::AgentProgress {
            call: call.clone(),
            steps: 5,
            context_used: Some(300),
            context_limit: Some(1000),
        },
    );

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    let _ = timeout(LIMIT, rx.recv()).await.unwrap().unwrap(); // AgentStarted
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event:
                LiveEvent::AgentProgress {
                    call: c,
                    steps,
                    context_used,
                    context_limit,
                },
        } => {
            assert_eq!(c, call);
            assert_eq!(steps, 5);
            assert_eq!(context_used, Some(300));
            assert_eq!(context_limit, Some(1000));
        }
        other => panic!("expected the finished agent's last progress, got {other:?}"),
    }
}

#[tokio::test]
async fn only_the_newest_100_agents_are_primed() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("queue-prime-cap");
    let (svc, _ctx) = make_root(settings, &project, Vec::new()).await;
    let chat = svc.watch().borrow()[0].id.clone();

    let calls: Vec<CallId> = (0..101).map(|_| CallId::new()).collect();
    for call in &calls {
        svc.publish(
            &chat,
            LiveEvent::AgentStarted {
                call: call.clone(),
                chat: ChatId::new(),
            },
        );
    }

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    let mut seen = Vec::new();
    // Each primed agent sends an AgentStarted and an AgentProgress.
    for _ in 0..200 {
        match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
            ChatPush::Live {
                event: LiveEvent::AgentStarted { call, .. },
            } => seen.push(call),
            ChatPush::Live {
                event: LiveEvent::AgentProgress { .. },
            } => {}
            other => panic!("unexpected priming event: {other:?}"),
        }
    }
    assert_eq!(seen.len(), 100, "only the newest 100 calls must be primed");
    assert!(
        !seen.contains(&calls[0]),
        "the oldest call must have been evicted"
    );
    assert!(
        seen.contains(&calls[100]),
        "the newest call must still be primed"
    );
}

#[tokio::test]
async fn agent_progress_counts_steps_and_context_on_the_parent_chat() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("agent-progress");
    let step = EngineStep {
        calls: Vec::new(),
        events: vec![tool_call_event(), usage_event(500)],
        outcome: TurnOutcome::Completed,
    };
    let (svc, ctx) = make_root(settings, &project, vec![step]).await;
    let (_, mut rx) = svc.subscribe(&ctx.chat, 10).await.expect("subscribe");

    let call_id = CallId::new();
    let spawn = SpawnAgent {
        agent: "helper".into(),
        task: "work".into(),
        activity: None,
        chat_id: None,
        model: None,
        variant: None,
        call: Some(call_id.clone()),
    };
    let report = svc
        .run_subagent(&ctx, spawn, CancellationToken::new())
        .await
        .expect("run_subagent");
    assert_eq!(report.status, ToolStatus::Ok);

    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::AgentStarted { call, chat },
        } => {
            assert_eq!(call, call_id);
            assert_eq!(chat, report.chat);
        }
        other => panic!("expected AgentStarted, got {other:?}"),
    }
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event:
                LiveEvent::AgentProgress {
                    call,
                    steps,
                    context_used,
                    context_limit,
                },
        } => {
            assert_eq!(call, call_id);
            assert_eq!(steps, 1);
            assert_eq!(context_used, None);
            assert_eq!(context_limit, None);
        }
        other => panic!("expected the first AgentProgress, got {other:?}"),
    }
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event:
                LiveEvent::AgentProgress {
                    call,
                    steps,
                    context_used,
                    context_limit,
                },
        } => {
            assert_eq!(call, call_id);
            assert_eq!(steps, 1);
            assert_eq!(context_used, Some(500));
            assert_eq!(context_limit, Some(100_000));
        }
        other => panic!("expected the second AgentProgress, got {other:?}"),
    }
}

#[tokio::test]
async fn a_user_prompt_in_a_finished_sub_agent_publishes_no_progress() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("agent-no-progress");
    let step1 = EngineStep {
        calls: Vec::new(),
        events: vec![tool_call_event(), common::committed_assistant("first done")],
        outcome: TurnOutcome::Completed,
    };
    let step2 = EngineStep {
        calls: Vec::new(),
        events: vec![tool_call_event()],
        outcome: TurnOutcome::Completed,
    };
    let (svc, ctx) = make_root(settings, &project, vec![step1, step2]).await;

    let spawn = SpawnAgent {
        agent: "helper".into(),
        task: "work".into(),
        activity: None,
        chat_id: None,
        model: None,
        variant: None,
        call: Some(CallId::new()),
    };
    let report = svc
        .run_subagent(&ctx, spawn, CancellationToken::new())
        .await
        .expect("run_subagent");
    let child = report.chat;

    let (_, mut root_rx) = svc.subscribe(&ctx.chat, 10).await.expect("subscribe root");
    let (_, mut child_rx) = svc.subscribe(&child, 10).await.expect("subscribe child");
    // Drain the priming of the first (finished) run's own agent entry before the real check.
    let _ = timeout(LIMIT, root_rx.recv()).await.unwrap().unwrap(); // AgentStarted
    let _ = timeout(LIMIT, root_rx.recv()).await.unwrap().unwrap(); // AgentProgress

    svc.send(
        &child,
        vec![Part::Text {
            text: "more".into(),
        }],
    )
    .await
    .expect("send more");
    common::wait_for_turn_finished(&mut child_rx).await;

    assert!(
        matches!(
            root_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "a plain user prompt on a finished sub-agent must publish no progress to its parent"
    );
}

#[tokio::test]
async fn a_resumed_subagent_announces_its_chat() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("agent-resume-announce");
    let (svc, ctx) = make_root(
        settings,
        &project,
        vec![
            common::completed_step("first"),
            common::completed_step("second"),
        ],
    )
    .await;

    let report1 = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "work".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: Some(CallId::new()),
            },
            CancellationToken::new(),
        )
        .await
        .expect("first run");

    let (_, mut rx) = svc.subscribe(&ctx.chat, 10).await.expect("subscribe");
    // Drain the priming of the first run's own (already finished) agent entry.
    let _ = timeout(LIMIT, rx.recv()).await.unwrap().unwrap(); // AgentStarted
    let _ = timeout(LIMIT, rx.recv()).await.unwrap().unwrap(); // AgentProgress

    let call2 = CallId::new();
    let report2 = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "more work".into(),
                activity: None,
                chat_id: Some(report1.chat.clone()),
                model: None,
                variant: None,
                call: Some(call2.clone()),
            },
            CancellationToken::new(),
        )
        .await
        .expect("resumed run");
    assert_eq!(report2.chat, report1.chat);

    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::AgentStarted { call, chat },
        } => {
            assert_eq!(call, call2);
            assert_eq!(chat, report1.chat);
        }
        other => panic!("expected AgentStarted for the resumed call, got {other:?}"),
    }
}

#[tokio::test]
async fn a_resumed_sub_agent_starts_counting_again() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("agent-resume-counts");
    let step1 = EngineStep {
        calls: Vec::new(),
        events: vec![tool_call_event(), usage_event(500)],
        outcome: TurnOutcome::Completed,
    };
    let step2 = EngineStep {
        calls: Vec::new(),
        events: vec![tool_call_event(), usage_event(200)],
        outcome: TurnOutcome::Completed,
    };
    let (svc, ctx) = make_root(settings, &project, vec![step1, step2]).await;

    let report1 = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "work".into(),
                activity: None,
                chat_id: None,
                model: None,
                variant: None,
                call: Some(CallId::new()),
            },
            CancellationToken::new(),
        )
        .await
        .expect("first run");

    let (_, mut rx) = svc.subscribe(&ctx.chat, 10).await.expect("subscribe");
    // Drain the priming of the first run's own (already finished) agent entry.
    let _ = timeout(LIMIT, rx.recv()).await.unwrap().unwrap(); // AgentStarted
    let _ = timeout(LIMIT, rx.recv()).await.unwrap().unwrap(); // AgentProgress

    let call2 = CallId::new();
    let report2 = svc
        .run_subagent(
            &ctx,
            SpawnAgent {
                agent: "helper".into(),
                task: "more".into(),
                activity: None,
                chat_id: Some(report1.chat.clone()),
                model: None,
                variant: None,
                call: Some(call2.clone()),
            },
            CancellationToken::new(),
        )
        .await
        .expect("resumed run");
    assert_eq!(report2.chat, report1.chat);

    let _ = timeout(LIMIT, rx.recv()).await.unwrap().unwrap(); // AgentStarted
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event:
                LiveEvent::AgentProgress {
                    call,
                    steps,
                    context_used,
                    ..
                },
        } => {
            assert_eq!(call, call2);
            assert_eq!(
                steps, 1,
                "a resumed sub-agent must count its own steps from zero"
            );
            assert_eq!(context_used, None);
        }
        other => panic!("expected the resumed run's first AgentProgress, got {other:?}"),
    }
    match timeout(LIMIT, rx.recv()).await.unwrap().unwrap() {
        ChatPush::Live {
            event: LiveEvent::AgentProgress {
                call, context_used, ..
            },
        } => {
            assert_eq!(call, call2);
            assert_eq!(
                context_used,
                Some(200),
                "a resumed run's context must not carry over the earlier one"
            );
        }
        other => panic!("expected the resumed run's second AgentProgress, got {other:?}"),
    }
}
