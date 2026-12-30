mod common;

use std::sync::Arc;
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{AttentionId, CallId, ChatId};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

struct CancelFirstEngine {
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    calls: std::sync::Mutex<u32>,
}

#[async_trait::async_trait]
impl TurnEngine for CancelFirstEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        let first = {
            let mut calls = self.calls.lock().unwrap();
            let was_first = *calls == 0;
            *calls += 1;
            was_first
        };
        if first {
            if let Some(tx) = self.started.lock().await.take() {
                let _ = tx.send(());
            }
            cancel.cancelled().await;
            return TurnOutcome::Cancelled;
        }
        let _ = events
            .send(common::committed_assistant("third-reply"))
            .await;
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

// Cancel rule: the current turn stops and every message still waiting in the queue at that
// moment is dropped; a message sent after cancel() returns queues and runs normally.
#[tokio::test]
async fn cancel_clears_queue_and_later_sends_still_run() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state2-cancel-queue");
    let (started_tx, started_rx) = oneshot::channel();
    let engine = Arc::new(CancelFirstEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        calls: std::sync::Mutex::new(0),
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
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    svc.send(
        &chat,
        vec![Part::Text {
            text: "first".into(),
        }],
    )
    .await
    .expect("send first");
    started_rx.await.expect("first turn started");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "second".into(),
        }],
    )
    .await
    .expect("send second");

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.queued, 1,
        "the second message must be visible in queued before cancel"
    );

    svc.cancel(&chat).await.expect("cancel");

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(summary.queued, 0, "cancel must clear the queue");

    common::wait_for_turn_finished(&mut rx).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    let has_second = history.iter().any(|r| {
        matches!(&r.body, LogBody::Message { message, .. }
            if matches!(message.role, Role::User)
                && message.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "second")))
    });
    assert!(!has_second, "a message queued before cancel must never run");

    svc.send(
        &chat,
        vec![Part::Text {
            text: "third".into(),
        }],
    )
    .await
    .expect("send third");
    common::wait_for_turn_finished(&mut rx).await;

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    let has_third = history.iter().any(|r| {
        matches!(&r.body, LogBody::Message { message, .. }
            if matches!(message.role, Role::User)
                && message.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "third")))
    });
    assert!(
        has_third,
        "a message sent after cancel returns must run normally"
    );
}

struct ParallelToolEngine {
    call_a: CallId,
    call_b: CallId,
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    release1: tokio::sync::Mutex<Option<oneshot::Receiver<()>>>,
    resolved_b: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    release2: tokio::sync::Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl TurnEngine for ParallelToolEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        let _ = events
            .send(TurnEvent::Committed {
                message: Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::ToolCall {
                            call: ToolCall {
                                id: self.call_a.clone(),
                                provider_id: "a".into(),
                                name: "read_file".into(),
                                args: serde_json::json!({}),
                            },
                        },
                        Part::ToolCall {
                            call: ToolCall {
                                id: self.call_b.clone(),
                                provider_id: "b".into(),
                                name: "gakode__spawn_agent".into(),
                                args: serde_json::json!({}),
                            },
                        },
                    ],
                },
            })
            .await;

        if let Some(tx) = self.started.lock().await.take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release1.lock().await.take() {
            let _ = rx.await;
        }

        let _ = events
            .send(TurnEvent::Committed {
                message: Message {
                    role: Role::User,
                    parts: vec![Part::ToolOutput {
                        call_id: self.call_b.clone(),
                        provider_id: "b".into(),
                        result: ToolResult::text("agent b done"),
                    }],
                },
            })
            .await;

        if let Some(tx) = self.resolved_b.lock().await.take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release2.lock().await.take() {
            let _ = rx.await;
        }

        let _ = events
            .send(TurnEvent::Committed {
                message: Message {
                    role: Role::User,
                    parts: vec![Part::ToolOutput {
                        call_id: self.call_a.clone(),
                        provider_id: "a".into(),
                        result: ToolResult::text("read done"),
                    }],
                },
            })
            .await;

        let _ = events.send(common::committed_assistant("final")).await;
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

// ToolRunning of parallel calls: step/state track the latest still running; once one of
// several resolves, step/state fall back to the one still running; WaitingAgents/Tool only end
// once every parallel call has a result.
#[tokio::test]
async fn parallel_tool_running_tracks_latest_and_waits_for_all_results() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state2-parallel-tools");

    let call_a = CallId::new();
    let call_b = CallId::new();
    let (started_tx, started_rx) = oneshot::channel();
    let (release1_tx, release1_rx) = oneshot::channel();
    let (resolved_b_tx, resolved_b_rx) = oneshot::channel();
    let (release2_tx, release2_rx) = oneshot::channel();
    let engine = Arc::new(ParallelToolEngine {
        call_a: call_a.clone(),
        call_b: call_b.clone(),
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release1: tokio::sync::Mutex::new(Some(release1_rx)),
        resolved_b: tokio::sync::Mutex::new(Some(resolved_b_tx)),
        release2: tokio::sync::Mutex::new(Some(release2_rx)),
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
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    started_rx.await.expect("turn started");

    // The gateway reports both calls running before either resolves.
    svc.publish(
        &chat,
        LiveEvent::ToolRunning {
            call: call_a.clone(),
            name: "read_file".into(),
            detail: "read a".into(),
        },
    );
    svc.publish(
        &chat,
        LiveEvent::ToolRunning {
            call: call_b.clone(),
            name: "gakode__spawn_agent".into(),
            detail: "spawn_agent helper".into(),
        },
    );

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.step.as_deref(),
        Some("spawn_agent helper"),
        "step must show the latest still-running call"
    );
    assert!(
        matches!(summary.state, ChatState::WaitingAgents),
        "got {:?}",
        summary.state
    );

    release1_tx.send(()).unwrap();
    resolved_b_rx.await.expect("call b resolved");
    tokio::time::sleep(Duration::from_millis(30)).await;

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.step.as_deref(),
        Some("read a"),
        "with one call still running, step must fall back to it"
    );
    assert!(
        matches!(summary.state, ChatState::Tool),
        "got {:?}",
        summary.state
    );

    release2_tx.send(()).unwrap();
    common::wait_for_turn_finished(&mut rx).await;

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert!(
        matches!(summary.state, ChatState::Idle),
        "WaitingAgents/Tool must end once every call has a result, got {:?}",
        summary.state
    );
}

struct OrderingEngine {
    failed_chat: std::sync::Mutex<Option<ChatId>>,
}

#[async_trait::async_trait]
impl TurnEngine for OrderingEngine {
    async fn run_turn(
        &self,
        input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        if self.failed_chat.lock().unwrap().as_ref() == Some(&input.ctx.chat) {
            return TurnOutcome::Failed {
                message: "boom".into(),
            };
        }
        let _ = events.send(TurnEvent::StepStarted { step: 0 }).await;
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

// IF-12: waiting for the user, failed, running, idle; newest first in each group.
#[tokio::test]
async fn summary_list_is_ordered_waiting_failed_running_idle_newest_first() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state2-ordering");

    let engine = Arc::new(OrderingEngine {
        failed_chat: std::sync::Mutex::new(None),
    });
    let native = engine.clone() as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");

    let new_chat = || NewChat {
        project: project.id.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };

    let idle_older = svc.create(new_chat()).await.expect("create idle_older");
    tokio::time::sleep(Duration::from_millis(20)).await;
    let idle_newer = svc.create(new_chat()).await.expect("create idle_newer");

    let waiting_chat = svc.create(new_chat()).await.expect("create waiting_chat");
    fakes.attention.set(vec![AttentionItem {
        id: AttentionId::new(),
        project: project.id.clone(),
        chat: waiting_chat.clone(),
        root_chat: waiting_chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 0,
        body: AttentionBody::Approval {
            tool: "write_file".into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        },
    }]);

    let failed_chat = svc.create(new_chat()).await.expect("create failed_chat");
    *engine.failed_chat.lock().unwrap() = Some(failed_chat.clone());
    let (_, mut failed_rx) = svc
        .subscribe(&failed_chat, 10)
        .await
        .expect("subscribe failed_chat");
    svc.send(&failed_chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send failed");
    common::wait_for_turn_finished(&mut failed_rx).await;

    let running_chat = svc.create(new_chat()).await.expect("create running_chat");
    svc.send(&running_chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send running");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let summaries = svc.watch().borrow().clone();
    let pos = |id: &ChatId| summaries.iter().position(|s| &s.id == id).unwrap();
    assert!(
        pos(&waiting_chat) < pos(&failed_chat),
        "waiting for the user must sort before a failed chat"
    );
    assert!(
        pos(&failed_chat) < pos(&running_chat),
        "a failed chat must sort before a running one"
    );
    assert!(
        pos(&running_chat) < pos(&idle_newer),
        "a running chat must sort before idle ones"
    );
    assert!(
        pos(&idle_newer) < pos(&idle_older),
        "within the same group, newer must sort first"
    );

    svc.cancel(&running_chat).await.expect("cancel running");
}

struct CountingAttention {
    inner: Arc<dyn Attention>,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl Attention for CountingAttention {
    fn watch(&self) -> tokio::sync::watch::Receiver<Vec<AttentionItem>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.watch()
    }

    async fn decide(&self, id: &AttentionId, d: Decision) -> DecideOutcome {
        self.inner.decide(id, d).await
    }

    fn reevaluate(&self, root_chat: &ChatId) {
        self.inner.reevaluate(root_chat);
    }
}

struct FloodEngine {
    started: tokio::sync::Mutex<Option<oneshot::Sender<()>>>,
    release: tokio::sync::Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl TurnEngine for FloodEngine {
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
        if let Some(rx) = self.release.lock().await.take() {
            let _ = rx.await;
        }
        let _ = events.send(TurnEvent::StepStarted { step: 0 }).await;
        for i in 0..200 {
            let _ = events
                .send(TurnEvent::TextDelta {
                    text: format!("{i}"),
                })
                .await;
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

// Many text deltas must not flood the summary overview: the list is only republished when
// something ChatSummary exposes actually changes.
#[tokio::test]
async fn many_text_deltas_do_not_flood_the_summary_refresh() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state2-flood");

    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let engine = Arc::new(FloodEngine {
        started: tokio::sync::Mutex::new(Some(started_tx)),
        release: tokio::sync::Mutex::new(Some(release_rx)),
    });
    let native = engine as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let counting = Arc::new(CountingAttention {
        inner: base.attention.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let deps = ChatDeps {
        attention: counting.clone(),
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

    let before = counting.calls.load(std::sync::atomic::Ordering::SeqCst);
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    started_rx.await.expect("turn started");
    release_tx.send(()).unwrap();
    common::wait_for_turn_finished(&mut rx).await;
    let after = counting.calls.load(std::sync::atomic::Ordering::SeqCst);

    // Each overlay_attention() call during a refresh is one attention.watch() call (one chat
    // here); a handful of real summary changes refresh, but the 199 no-op deltas must not.
    assert!(
        after - before < 10,
        "200 text deltas must not each trigger a summary refresh, got {} refreshes",
        after - before
    );
}

// Title of a new chat from the first message when none was given.
#[tokio::test]
async fn title_is_derived_from_the_first_message_when_none_was_given() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("state2-title");
    let deps = common::make_deps(
        settings.clone(),
        &project,
        vec![common::completed_step("ok"), common::completed_step("ok2")],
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

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.title, "New chat",
        "an untitled chat must show the display fallback before any message"
    );

    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(
        &chat,
        vec![Part::Text {
            text: "  Please refactor the parser module\nand add tests".into(),
        }],
    )
    .await
    .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.title, "Please refactor the parser module",
        "the title must be derived from the first line of the first message"
    );

    let history = svc.history(&chat, u64::MAX, 100).await.unwrap();
    let logged_title = history.iter().find_map(|r| match &r.body {
        LogBody::Changed {
            change: ChatChange::Title { title },
        } => Some(title.clone()),
        _ => None,
    });
    assert_eq!(
        logged_title.as_deref(),
        Some("Please refactor the parser module"),
        "the derived title must be logged so it survives a restart"
    );

    svc.send(
        &chat,
        vec![Part::Text {
            text: "something else entirely".into(),
        }],
    )
    .await
    .expect("send second");
    common::wait_for_turn_finished(&mut rx).await;
    let summaries = svc.watch().borrow().clone();
    let summary = summaries.iter().find(|s| s.id == chat).unwrap();
    assert_eq!(
        summary.title, "Please refactor the parser module",
        "a later message must not re-derive the title"
    );
}
