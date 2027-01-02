mod common;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use gakode_chats::{ChatDeps, ChatService};
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::ChatId;
use tokio_util::sync::CancellationToken;

// Cancel of a parent cancels waiting sub-agents, also those that still wait for the project
// start (the cancel parameter passed into run_subagent is what `ensure_prompt`'s wait is a
// child of).
#[tokio::test]
async fn cancel_ends_subagent_wait_for_project_start() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("chats3-subagent-wait");
    let scripted = common::ScriptedProjects::new(&project, common::ReadyMode::Forever);
    let deps = common::make_deps_with_projects(settings.clone(), scripted, Vec::new(), Vec::new());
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

    let cancel = CancellationToken::new();
    let svc2 = svc.clone();
    let ctx2 = ctx.clone();
    let cancel2 = cancel.clone();
    let fut = tokio::spawn(async move {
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
            cancel2,
        )
        .await
    });

    // Give run_subagent time to enqueue and reach the ensure_prompt/ready() wait.
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();

    let report = tokio::time::timeout(Duration::from_secs(3), fut)
        .await
        .expect("cancelling must end the wait for the project, not hang forever")
        .unwrap()
        .expect("run_subagent still returns a report");
    assert_eq!(report.status, ToolStatus::Cancelled);
}

struct SlowReadStore {
    inner: Arc<dyn ChatStore>,
    delay: Duration,
}

impl ChatStore for SlowReadStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.inner.append(chat, body)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        std::thread::sleep(self.delay);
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

// The store runs on blocking file access: a long log's read must not stall the async runtime.
// On a current-thread runtime, a direct (non-spawn_blocking) read would starve every other
// task for the whole delay; with spawn_blocking an unrelated task still completes promptly.
#[tokio::test(flavor = "current_thread")]
async fn slow_store_read_does_not_stall_the_runtime() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats3-slow-store");
    let (base, _fakes) =
        common::make_deps_with_fakes(settings.clone(), &project, Vec::new(), Vec::new());
    let inner = base.store.clone();
    let slow = Arc::new(SlowReadStore {
        inner,
        delay: Duration::from_millis(300),
    });
    let deps = ChatDeps {
        store: slow,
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

    let svc2 = svc.clone();
    let chat2 = chat.clone();
    let subscribe_fut = tokio::spawn(async move { svc2.subscribe(&chat2, 10).await });
    tokio::time::sleep(Duration::from_millis(30)).await;

    let quick = tokio::spawn(async { 1 + 1 });
    let result = tokio::time::timeout(Duration::from_millis(150), quick).await;
    assert!(
        result.is_ok(),
        "an unrelated task must not be starved by a slow store read"
    );

    subscribe_fut
        .await
        .unwrap()
        .expect("subscribe still completes");
}

// A chat whose project was forgotten: spawning a *new* sub-agent for it fails cleanly
// (NotFound) instead of panicking, once the project is no longer in Projects::watch().
#[tokio::test]
async fn run_subagent_fails_cleanly_when_project_forgotten_mid_chat() {
    let settings = common::settings_for(
        "test",
        "fake",
        "model-a",
        vec![common::lead_agent(), common::helper_agent()],
    );
    let project = common::make_project("chats3-forgotten");
    let scripted = common::ScriptedProjects::new(
        &project,
        common::ReadyMode::Immediate(WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: Vec::new(),
            agents_md: Vec::new(),
        }),
    );
    let deps =
        common::make_deps_with_projects(settings.clone(), scripted.clone(), Vec::new(), Vec::new());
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

    scripted.forget_project();

    let result = svc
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
        .await;
    assert!(
        matches!(result, Err(ServiceError::NotFound)),
        "got {result:?}"
    );

    // The root chat itself, already created, must still be visible and usable.
    let summaries = svc.watch().borrow().clone();
    assert!(summaries.iter().any(|s| s.id == root));
}

// create() on a project that was never registered must fail cleanly too.
#[tokio::test]
async fn create_fails_when_project_was_never_registered() {
    let settings = common::settings_for("test", "fake", "model-a", vec![common::lead_agent()]);
    let project = common::make_project("chats3-create-forgotten");
    let deps = common::make_deps(settings.clone(), &project, Vec::new(), Vec::new());
    let svc = ChatService::new(deps).expect("constructs");

    let new = NewChat {
        project: gakode_core::ProjectId::from_root(std::path::Path::new("/does/not/exist/chats3")),
        agent: Some("lead".into()),
        profile: Some("test".into()),
        title: None,
    };
    let result = svc.create(new).await;
    assert!(
        matches!(result, Err(ServiceError::NotFound)),
        "got {result:?}"
    );
}
