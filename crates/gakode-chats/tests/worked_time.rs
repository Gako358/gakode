mod common;

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{ChatId, ProjectId, TurnId};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A `TurnEngine` that sleeps a scripted duration per call (one per `run_turn`, the last one
/// repeating once exhausted) before completing, so working-time tests can tell two turns'
/// elapsed times apart without relying on sub-millisecond engine latency.
struct DelayEngine {
    delays: Mutex<VecDeque<Duration>>,
}

impl DelayEngine {
    fn new(delays: Vec<Duration>) -> Arc<Self> {
        Arc::new(Self {
            delays: Mutex::new(delays.into()),
        })
    }
}

#[async_trait::async_trait]
impl TurnEngine for DelayEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        _cancel: CancellationToken,
    ) -> TurnOutcome {
        let delay = {
            let mut delays = self.delays.lock().unwrap();
            if delays.len() > 1 {
                delays.pop_front().unwrap()
            } else {
                delays.front().copied().unwrap_or_default()
            }
        };
        tokio::time::sleep(delay).await;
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

fn find_summary(svc: &ChatService, chat: &ChatId) -> ChatSummary {
    svc.watch()
        .borrow()
        .iter()
        .find(|s| &s.id == chat)
        .cloned()
        .expect("chat summary present")
}

async fn new_chat(svc: &ChatService, project: &ProjectId) -> ChatId {
    svc.create(NewChat {
        project: project.clone(),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    })
    .await
    .expect("create")
}

#[tokio::test]
async fn one_finished_turn_sets_last_worked_ms_equal_to_worked_ms() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("worked-time-one-turn");
    let native = DelayEngine::new(vec![Duration::from_millis(100)]) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");
    let chat = new_chat(&svc, &project.id).await;
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;

    let summary = find_summary(&svc, &chat);
    assert_eq!(
        summary.last_worked_ms,
        Some(summary.worked_ms),
        "a single finished turn's last_worked_ms must equal worked_ms"
    );
    assert!(
        summary.worked_ms >= 80,
        "worked_ms should cover the turn's own duration, got {}",
        summary.worked_ms
    );
}

#[tokio::test]
async fn starting_turn_runs_the_clock_until_cancelled() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("worked-time-starting");
    let scripted = common::ScriptedProjects::new(&project, common::ReadyMode::Forever);
    let deps = common::make_deps_with_projects(settings.clone(), scripted, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");
    let chat = new_chat(&svc, &project.id).await;
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");
    svc.send(&chat, vec![Part::Text { text: "go".into() }])
        .await
        .expect("send");
    tokio::time::sleep(Duration::from_millis(50)).await;

    let summary = find_summary(&svc, &chat);
    assert!(
        matches!(summary.state, ChatState::Starting),
        "got {:?}",
        summary.state
    );
    assert!(
        summary.turn_started.is_some(),
        "turn_started must be set while the turn waits for the project"
    );
    assert_eq!(
        summary.last_worked_ms, None,
        "the clock must still be running while starting"
    );

    svc.cancel(&chat).await.expect("cancel");
    tokio::time::timeout(
        Duration::from_secs(3),
        common::wait_for_turn_finished(&mut rx),
    )
    .await
    .expect("turn finishes after cancel");

    let summary = find_summary(&svc, &chat);
    assert!(
        summary.last_worked_ms.is_some(),
        "cancelling a started turn must close its clock"
    );
}

#[tokio::test]
async fn two_prompts_sum_worked_ms_last_covers_only_the_second() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("worked-time-two-prompts");
    let native = DelayEngine::new(vec![Duration::from_millis(150), Duration::from_millis(150)])
        as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>;
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps = ChatDeps {
        engines: Engines { native, claude },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");
    let chat = new_chat(&svc, &project.id).await;
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

    svc.send(&chat, vec![Part::Text { text: "one".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;
    let after_first = find_summary(&svc, &chat);
    assert_eq!(after_first.last_worked_ms, Some(after_first.worked_ms));
    assert!(
        after_first.worked_ms >= 120,
        "first turn should take at least its own duration, got {}",
        after_first.worked_ms
    );

    svc.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .expect("send");
    common::wait_for_turn_finished(&mut rx).await;
    let after_second = find_summary(&svc, &chat);

    assert!(
        after_second.worked_ms >= after_first.worked_ms + 120,
        "worked_ms must be the sum of both turns, got {} after the first turn alone took {}",
        after_second.worked_ms,
        after_first.worked_ms
    );
    let last = after_second
        .last_worked_ms
        .expect("the second turn must set last_worked_ms");
    assert_eq!(
        last,
        after_second.worked_ms - after_first.worked_ms,
        "last_worked_ms must cover only the second turn, got {last}, worked_ms went from {} to {}",
        after_first.worked_ms,
        after_second.worked_ms
    );
}

#[tokio::test]
async fn hook_follow_up_keeps_one_continuous_clock() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("worked-time-follow-up");
    let base =
        common::make_deps_with_hook(settings.clone(), &project, Vec::new(), Vec::new(), |_req| {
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
    // The original prompt (slow) is followed by a much shorter hook follow-up: if the
    // follow-up's own time replaced the original prompt's instead of continuing it,
    // last_worked_ms would come out near the short duration instead of the sum.
    let native = DelayEngine::new(vec![Duration::from_millis(150), Duration::from_millis(50)])
        as Arc<dyn TurnEngine>;
    let deps = ChatDeps {
        engines: Engines {
            native,
            claude: base.engines.claude.clone(),
        },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs");
    let chat = new_chat(&svc, &project.id).await;
    let (_, mut rx) = svc.subscribe(&chat, 10).await.expect("subscribe");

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
        "the original turn and its follow-up must both finish"
    );

    let summary = find_summary(&svc, &chat);
    assert_eq!(
        summary.last_worked_ms,
        Some(summary.worked_ms),
        "one prompt plus its follow-up must count as a single worked-time entry"
    );
    assert!(
        summary.worked_ms >= 170,
        "last_worked_ms must cover both the original prompt and its follow-up, got {}",
        summary.worked_ms
    );
}

/// A `ChatStore` double over a fixed, explicitly-timestamped record list, for exercising
/// `recovery::rebuild`'s clock math without `MemoryStore`'s always-`now()` stamping.
struct FixedStore {
    chat: ChatId,
    records: Mutex<Vec<LogRecord>>,
    next_seq: Mutex<u64>,
}

impl FixedStore {
    fn new(chat: ChatId, records: Vec<LogRecord>) -> Arc<Self> {
        let next_seq = records.last().map(|r| r.seq + 1).unwrap_or(0);
        Arc::new(Self {
            chat,
            records: Mutex::new(records),
            next_seq: Mutex::new(next_seq),
        })
    }
}

impl ChatStore for FixedStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.append(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        assert_eq!(chat, &self.chat, "FixedStore only holds one chat");
        let mut next_seq = self.next_seq.lock().unwrap();
        let seq = *next_seq;
        *next_seq += 1;
        // Restart-synthesized records land far past any real activity timestamp used in
        // these tests, standing in for the wall-clock downtime a real restart would add.
        let record = LogRecord {
            v: 1,
            seq,
            at: 1_000_000 + seq,
            body,
        };
        self.records.lock().unwrap().push(record.clone());
        Ok(record)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        if chat == &self.chat {
            Ok(self.records.lock().unwrap().clone())
        } else {
            Ok(Vec::new())
        }
    }

    fn list(&self) -> io::Result<Vec<ChatId>> {
        Ok(vec![self.chat.clone()])
    }

    fn delete(&self, _chat: &ChatId) -> io::Result<()> {
        Ok(())
    }

    fn put_blob(&self, _chat: &ChatId, data: &[u8]) -> io::Result<String> {
        Ok(gakode_core::sha256_hex(data))
    }

    fn get_blob(&self, _chat: &ChatId, _sha: &str) -> io::Result<Vec<u8>> {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no blobs in FixedStore",
        ))
    }
}

fn chat_created(project: &ProjectSummary) -> LogBody {
    LogBody::ChatCreated {
        project: project.id.clone(),
        root: project.root.clone(),
        agent: "lead".into(),
        profile: "test".into(),
        engine: EngineKind::Native,
        parent: None,
        title: "t".into(),
    }
}

fn turn_started(turn: &TurnId) -> LogBody {
    LogBody::TurnStarted {
        turn: turn.clone(),
        model: gakode_core::config::ModelRef {
            provider: "fake".into(),
            model: "model-a".into(),
        },
        variant: None,
        command: None,
    }
}

#[test]
fn recovery_sums_completed_turns_from_the_log() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("worked-time-recovery-sum");
    let chat_id = ChatId::new();
    let turn1 = TurnId::new();
    let turn2 = TurnId::new();
    let records = vec![
        LogRecord {
            v: 1,
            seq: 0,
            at: 0,
            body: chat_created(&project),
        },
        LogRecord {
            v: 1,
            seq: 1,
            at: 0,
            body: turn_started(&turn1),
        },
        LogRecord {
            v: 1,
            seq: 2,
            at: 100,
            body: LogBody::TurnFinished {
                turn: turn1,
                outcome: FinishKind::Completed,
                error: None,
            },
        },
        LogRecord {
            v: 1,
            seq: 3,
            at: 200,
            body: turn_started(&turn2),
        },
        LogRecord {
            v: 1,
            seq: 4,
            at: 350,
            body: LogBody::TurnFinished {
                turn: turn2,
                outcome: FinishKind::Completed,
                error: None,
            },
        },
    ];
    let store = FixedStore::new(chat_id.clone(), records);
    let deps = common::make_deps_with_store(settings, &project, Vec::new(), Vec::new(), store);
    let svc = ChatService::new(deps).expect("recovers");
    let summary = find_summary(&svc, &chat_id);
    assert_eq!(
        summary.worked_ms, 250,
        "worked_ms must sum both completed turns"
    );
    assert_eq!(
        summary.last_worked_ms,
        Some(150),
        "last_worked_ms must be only the second turn"
    );
    assert_eq!(
        summary.turn_started, None,
        "turn_started must stay cleared after recovery"
    );
}

#[test]
fn recovery_excludes_crash_downtime_on_the_first_and_second_reload() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("worked-time-recovery-crash");
    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let seed = vec![
        LogRecord {
            v: 1,
            seq: 0,
            at: 0,
            body: chat_created(&project),
        },
        LogRecord {
            v: 1,
            seq: 1,
            at: 0,
            body: turn_started(&turn),
        },
        LogRecord {
            v: 1,
            seq: 2,
            at: 50,
            body: LogBody::Message {
                turn,
                message: Message {
                    role: Role::User,
                    parts: vec![Part::Text { text: "hi".into() }],
                },
            },
        },
    ];
    let store = FixedStore::new(chat_id.clone(), seed);

    let deps = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let svc = ChatService::new(deps).expect("recovers on first reload");
    let summary = find_summary(&svc, &chat_id);
    assert!(
        matches!(summary.state, ChatState::Interrupted),
        "got {:?}",
        summary.state
    );
    assert_eq!(
        summary.worked_ms, 50,
        "the first reload must exclude the downtime after the last real activity"
    );
    assert_eq!(summary.last_worked_ms, Some(50));

    // Second reload: the store now also holds the first reload's own synthesized
    // TurnFinished{Interrupted}, timestamped far later (simulated downtime); a second
    // rebuild must still use the last *real* activity, not that record's own `at`.
    let deps2 =
        common::make_deps_with_store(settings, &project, Vec::new(), Vec::new(), store.clone());
    let svc2 = ChatService::new(deps2).expect("recovers on second reload");
    let summary2 = find_summary(&svc2, &chat_id);
    assert_eq!(
        summary2.worked_ms, 50,
        "a second reload over the same crash must not add the first reload's own downtime"
    );
    assert_eq!(summary2.last_worked_ms, Some(50));
}
