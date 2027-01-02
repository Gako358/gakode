mod common;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{CallId, ChatId, TurnId};

fn chat_created(project: &ProjectSummary, agent: &str) -> LogBody {
    LogBody::ChatCreated {
        project: project.id.clone(),
        root: project.root.clone(),
        agent: agent.into(),
        profile: "test".into(),
        engine: EngineKind::Native,
        parent: None,
        title: "t".into(),
    }
}

async fn wait_for_state(svc: &Arc<ChatService>, chat: &ChatId, pred: impl Fn(&ChatState) -> bool) {
    for _ in 0..200 {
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

fn text_of(message: &Message) -> Option<&str> {
    match message.parts.first() {
        Some(Part::Text { text }) => Some(text.as_str()),
        _ => None,
    }
}

// Compares the history an engine receives for a multi-turn conversation built without any
// restart against the same conversation with a daemon restart in the middle (AC5: the engine
// gets the same history either way).
#[tokio::test]
async fn engine_history_matches_uninterrupted_history_after_a_restart() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);

    let project_a = common::make_project("lazy-history-no-restart");
    let native_a = FakeEngine::new(vec![
        common::completed_step("reply one"),
        common::completed_step("reply two"),
    ]);
    let (base_a, _fakes_a) =
        common::make_deps_with_fakes(settings.clone(), &project_a, Vec::new(), Vec::new());
    let deps_a = ChatDeps {
        engines: Engines {
            native: native_a.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base_a
    };
    let svc_a = ChatService::new(deps_a).expect("constructs");
    let chat_a = svc_a
        .create(NewChat {
            project: project_a.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .unwrap();
    let (_, mut rx_a) = svc_a.subscribe(&chat_a, 10).await.unwrap();
    svc_a
        .send(&chat_a, vec![Part::Text { text: "one".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx_a).await;
    svc_a
        .send(&chat_a, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx_a).await;
    let baseline = native_a.inputs()[1].history.clone();

    let project_b = common::make_project("lazy-history-restart");
    let native_b1 = FakeEngine::new(vec![common::completed_step("reply one")]);
    let (base_b1, _fakes_b1) =
        common::make_deps_with_fakes(settings.clone(), &project_b, Vec::new(), Vec::new());
    let store_b = base_b1.store.clone();
    let deps_b1 = ChatDeps {
        engines: Engines {
            native: native_b1.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base_b1
    };
    let svc_b1 = ChatService::new(deps_b1).expect("constructs");
    let chat_b = svc_b1
        .create(NewChat {
            project: project_b.id.clone(),
            agent: Some("lead".into()),
            profile: Some("test".into()),
            title: None,
        })
        .await
        .unwrap();
    let (_, mut rx_b1) = svc_b1.subscribe(&chat_b, 10).await.unwrap();
    svc_b1
        .send(&chat_b, vec![Part::Text { text: "one".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx_b1).await;

    // "Restart": a fresh service over the same store; the chat is recovered `OnDisk`.
    let native_b2 = FakeEngine::new(vec![common::completed_step("reply two")]);
    let (base_b2, _fakes_b2) =
        common::make_deps_with_fakes(settings.clone(), &project_b, Vec::new(), Vec::new());
    let deps_b2 = ChatDeps {
        store: store_b,
        engines: Engines {
            native: native_b2.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base_b2
    };
    let svc_b2 = ChatService::new(deps_b2).expect("recovers");
    let (_, mut rx_b2) = svc_b2.subscribe(&chat_b, 10).await.unwrap();
    svc_b2
        .send(&chat_b, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx_b2).await;
    let after_restart = native_b2.inputs()[0].history.clone();

    assert_eq!(
        baseline, after_restart,
        "the engine must see the same history after a restart as without one"
    );
}

// The history reset by a compaction must survive a restart: the engine must see only the
// summary plus whatever is sent afterwards, not the pre-compaction messages.
#[tokio::test]
async fn history_after_compaction_survives_a_restart() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("lazy-history-compaction");
    let native1 = FakeEngine::new(vec![common::completed_step("reply one")]);
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines {
            native: native1.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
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
        .unwrap();
    let (_, mut rx) = svc.subscribe(&chat, 10).await.unwrap();
    svc.send(&chat, vec![Part::Text { text: "one".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx).await;
    svc.compact(&chat).await.expect("compact");

    // Restart right after the compaction, before any new turn touches the history.
    let native2 = FakeEngine::new(vec![common::completed_step("reply two")]);
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: store.clone(),
        engines: Engines {
            native: native2.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    let (_, mut rx2) = svc2.subscribe(&chat, 10).await.unwrap();
    svc2.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx2).await;

    let input = &native2.inputs()[0];
    let texts: Vec<Option<&str>> = input.history.iter().map(text_of).collect();
    assert_eq!(
        texts,
        vec![Some("summary"), Some("two")],
        "the compacted history, not the pre-compaction one, must survive the restart"
    );
}

// A ToolCall left without a result by a daemon restart is synthesized into the log as an
// `Interrupted` output; a later `ensure_history` must replay that synthesized record alongside
// the messages that came before it.
#[tokio::test]
async fn interrupted_tool_call_history_survives_a_restart() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("lazy-history-interrupted");
    let chat_id = ChatId::new();
    let turn = TurnId::new();
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "read_file".into(),
        args: serde_json::json!({}),
    };
    let store = MemoryStore::new();
    store
        .create(&chat_id, chat_created(&project, "lead"))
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
            LogBody::Message {
                turn: turn.clone(),
                message: Message {
                    role: Role::User,
                    parts: vec![Part::Text { text: "hi".into() }],
                },
            },
        )
        .unwrap();
    store
        .append(
            &chat_id,
            LogBody::Message {
                turn: turn.clone(),
                message: Message {
                    role: Role::Assistant,
                    parts: vec![Part::ToolCall { call: call.clone() }],
                },
            },
        )
        .unwrap();

    let native = FakeEngine::new(vec![common::completed_step("reply two")]);
    let base = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let deps = ChatDeps {
        engines: Engines {
            native: native.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base
    };
    let svc = ChatService::new(deps).expect("recovers despite the open turn");

    let (_, mut rx) = svc.subscribe(&chat_id, 10).await.unwrap();
    svc.send(&chat_id, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx).await;

    let input = &native.inputs()[0];
    let has_interrupted_output = input.history.iter().any(|m| {
        m.parts.iter().any(|p| {
            matches!(
                p,
                Part::ToolOutput { call_id, result, .. }
                    if call_id == &call.id && matches!(result.status, ToolStatus::Interrupted)
            )
        })
    });
    assert!(
        has_interrupted_output,
        "the restart-synthesized interrupted tool output must reach the engine's history"
    );
    assert!(
        input.history.iter().any(|m| text_of(m) == Some("hi")),
        "history from before the restart must survive alongside the synthesized output"
    );
}

/// Fails `read()` for every chat while `fail` is set, otherwise delegates to `inner`.
/// `append()` always delegates, so a failed load does not prevent the message that triggered
/// it from being persisted.
struct ToggledReadStore {
    inner: Arc<dyn ChatStore>,
    fail: AtomicBool,
}

impl ToggledReadStore {
    fn new(inner: Arc<dyn ChatStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            fail: AtomicBool::new(false),
        })
    }

    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }
}

impl ChatStore for ToggledReadStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.append(chat, body)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        if self.fail.load(Ordering::SeqCst) {
            Err(io::Error::other("simulated read failure"))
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

// A history load that fails (the chat's log became unreadable after the daemon already
// started) must fail that turn visibly without ever reaching the engine, and must not drop
// the message that triggered it; the next message tries the load again and, once it succeeds,
// the engine sees every message, including the one from the failed attempt.
#[tokio::test]
async fn failed_history_load_then_a_successful_retry() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("lazy-history-retry");
    let chat_id = ChatId::new();
    let raw = MemoryStore::new();
    raw.create(&chat_id, chat_created(&project, "lead"))
        .unwrap();
    let toggled = ToggledReadStore::new(raw);

    let native = FakeEngine::new(vec![common::completed_step("reply")]);
    let base = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        toggled.clone(),
    );
    let deps = ChatDeps {
        engines: Engines {
            native: native.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs (startup read still succeeds)");

    toggled.set_fail(true);
    svc.send(&chat_id, vec![Part::Text { text: "one".into() }])
        .await
        .unwrap();
    wait_for_state(&svc, &chat_id, |s| matches!(s, ChatState::Failed { .. })).await;
    assert_eq!(
        native.inputs().len(),
        0,
        "the engine must not run while the history load is failing"
    );

    toggled.set_fail(false);
    svc.send(&chat_id, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    wait_for_state(&svc, &chat_id, |s| matches!(s, ChatState::Idle)).await;

    let input = &native.inputs()[0];
    let texts: Vec<Option<&str>> = input.history.iter().map(text_of).collect();
    assert_eq!(
        texts,
        vec![Some("one"), Some("two")],
        "the retry must see the message logged during the failed attempt too"
    );
}

/// Returns an empty record list for every chat while `empty` is set, simulating a missing or
/// truncated log file, instead of an `io::Error`.
struct ReturnsEmptyStore {
    inner: Arc<dyn ChatStore>,
    empty: AtomicBool,
}

impl ReturnsEmptyStore {
    fn new(inner: Arc<dyn ChatStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            empty: AtomicBool::new(false),
        })
    }

    fn set_empty(&self, empty: bool) {
        self.empty.store(empty, Ordering::SeqCst);
    }
}

impl ChatStore for ReturnsEmptyStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.append(chat, body)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        if self.empty.load(Ordering::SeqCst) {
            Ok(Vec::new())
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

// A log that reads back empty (missing file, truncated read, ...) even though this chat's
// cached seq says otherwise must never be accepted as "this chat has no history": that would
// silently lose every message already recorded.
#[tokio::test]
async fn missing_log_file_is_not_treated_as_an_empty_chat() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("lazy-history-missing-log");
    let chat_id = ChatId::new();
    let raw = MemoryStore::new();
    raw.create(&chat_id, chat_created(&project, "lead"))
        .unwrap();
    raw.append(
        &chat_id,
        LogBody::Message {
            turn: TurnId::new(),
            message: Message {
                role: Role::User,
                parts: vec![Part::Text { text: "hi".into() }],
            },
        },
    )
    .unwrap();
    let store = ReturnsEmptyStore::new(raw);

    let native = FakeEngine::new(vec![common::completed_step("reply")]);
    let base = common::make_deps_with_store(
        settings.clone(),
        &project,
        Vec::new(),
        Vec::new(),
        store.clone(),
    );
    let deps = ChatDeps {
        engines: Engines {
            native: native.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base
    };
    let svc = ChatService::new(deps).expect("constructs (startup read is the real one)");

    store.set_empty(true);
    svc.send(&chat_id, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    wait_for_state(&svc, &chat_id, |s| matches!(s, ChatState::Failed { .. })).await;
    assert_eq!(
        native.inputs().len(),
        0,
        "an empty-looking log must not be handed to the engine as real history"
    );

    store.set_empty(false);
    svc.send(
        &chat_id,
        vec![Part::Text {
            text: "three".into(),
        }],
    )
    .await
    .unwrap();
    wait_for_state(&svc, &chat_id, |s| matches!(s, ChatState::Idle)).await;

    let input = &native.inputs()[0];
    let texts: Vec<Option<&str>> = input.history.iter().map(text_of).collect();
    assert_eq!(texts, vec![Some("hi"), Some("two"), Some("three")]);
}

// compact() (the engine-run summarization, distinct from request_compaction()) must work the
// very first time anything touches a chat right after a restart, while its history is still
// `OnDisk`.
#[tokio::test]
async fn compact_works_right_after_restart_while_history_is_on_disk() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("lazy-history-compact-on-disk");
    let native1 = FakeEngine::new(vec![common::completed_step("reply one")]);
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines {
            native: native1.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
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
        .unwrap();
    let (_, mut rx) = svc.subscribe(&chat, 10).await.unwrap();
    svc.send(&chat, vec![Part::Text { text: "one".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx).await;

    // Restart: a fresh service, history `OnDisk` until something needs it.
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: store.clone(),
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");

    svc2.compact(&chat)
        .await
        .expect("compact must work right after restart, while OnDisk");

    let history = svc2.history(&chat, u64::MAX, 100).await.unwrap();
    assert!(
        history
            .iter()
            .any(|r| matches!(r.body, LogBody::Compaction { .. })),
        "compact() must log a Compaction record even while the chat is still OnDisk"
    );
}

/// Counts calls to `get_blob`, otherwise delegating everything to `inner`.
struct CountingStore {
    inner: Arc<dyn ChatStore>,
    get_blob_calls: AtomicUsize,
}

impl CountingStore {
    fn new(inner: Arc<dyn ChatStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            get_blob_calls: AtomicUsize::new(0),
        })
    }

    fn get_blob_calls(&self) -> usize {
        self.get_blob_calls.load(Ordering::SeqCst)
    }
}

impl ChatStore for CountingStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.append(chat, body)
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
        self.get_blob_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.get_blob(chat, sha)
    }
}

// Recovery keeps only a prompt's blob names (PromptSlot::Stored); it must not read the blobs
// themselves until ensure_prompt actually needs the prompt.
#[tokio::test]
async fn no_blob_reads_until_the_prompt_is_needed() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("lazy-history-no-blob-reads");

    let native1 = FakeEngine::new(vec![common::completed_step("reply one")]);
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let raw_store = base.store.clone();
    let deps = ChatDeps {
        engines: Engines {
            native: native1.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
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
        .unwrap();
    let (_, mut rx) = svc.subscribe(&chat, 10).await.unwrap();
    svc.send(&chat, vec![Part::Text { text: "one".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx).await;

    // Restart behind a counting store: recovery must not read any blob.
    let counting = CountingStore::new(raw_store);
    let native2 = FakeEngine::new(vec![common::completed_step("reply two")]);
    let (base2, _fakes2) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let deps2 = ChatDeps {
        store: counting.clone(),
        engines: Engines {
            native: native2.clone() as Arc<dyn TurnEngine>,
            claude: FakeEngine::new(Vec::new()) as Arc<dyn TurnEngine>,
        },
        ..base2
    };
    let svc2 = ChatService::new(deps2).expect("recovers");
    assert_eq!(
        counting.get_blob_calls(),
        0,
        "recovery must keep only the prompt's blob names, not read them"
    );

    let (_, mut rx2) = svc2.subscribe(&chat, 10).await.unwrap();
    svc2.send(&chat, vec![Part::Text { text: "two".into() }])
        .await
        .unwrap();
    common::wait_for_turn_finished(&mut rx2).await;
    assert!(
        counting.get_blob_calls() >= 2,
        "ensure_prompt must load the stored blobs once the prompt is actually needed"
    );
}
