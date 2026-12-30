// Shared across several integration test binaries; each one uses only a subset of
// this module's items, so the rest would otherwise trip the workspace's dead-code lint.
#![allow(dead_code)]

use gakode_contracts::testing::{
    FakeAttention, FakeChats, FakeModel, FakeProjects, FakeRegistry, FakeTerminals, test_settings,
};
use gakode_contracts::{
    Chats, ClientFrame, EngineKind, ModelInfo, PROTOCOL, ServerFrame, SettingsHandle, WorkerReady,
};
use gakode_core::config::ModelRef;
use gakode_core::{Paths, read_frame, write_frame};
use gakode_daemon::DaemonParts;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub struct TestDaemon {
    pub dir: PathBuf,
    pub paths: Paths,
    pub shutdown: CancellationToken,
    pub chats: Arc<FakeChats>,
    pub attention: Arc<FakeAttention>,
    pub projects: Arc<FakeProjects>,
    pub terminals: Arc<FakeTerminals>,
    pub handle: JoinHandle<()>,
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        self.shutdown.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

// Unix socket paths are limited to 108 bytes (`sun_path`), so the fixture directory
// name must stay short regardless of how descriptive the caller's `tag` is.
fn make_dir(_tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("gkd-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn test_paths(dir: &std::path::Path) -> Paths {
    Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.join("state"),
        runtime_dir: dir.join("runtime"),
    }
}

fn default_registry() -> Arc<FakeRegistry> {
    FakeRegistry::new(
        ModelInfo {
            model: ModelRef {
                provider: "test".to_string(),
                model: "test".to_string(),
            },
            engine: EngineKind::Native,
            context_tokens: None,
            max_output_tokens: 1000,
            price: None,
            images: false,
        },
        FakeModel::new(vec![]),
    )
}

fn default_projects() -> Arc<FakeProjects> {
    let ready = WorkerReady {
        protocol: PROTOCOL,
        tools: vec![],
        mcp: vec![],
        agents_md: vec![],
    };
    FakeProjects::new(ready, |_req| {
        Err(gakode_contracts::WorkerError::Invalid {
            message: "unused in tests".into(),
        })
    })
}

pub async fn spawn_daemon(tag: &str, notifier: Arc<dyn gakode_daemon::Notifier>) -> TestDaemon {
    spawn_daemon_with(tag, notifier, None, None).await
}

/// Like [`spawn_daemon`], but lets a test override the settings handle (e.g. to
/// make `reload()` fail) or the `Chats` implementation (e.g. to make a specific
/// chat id behave as deleted), which the plain `Fake*` constructors cannot do.
pub async fn spawn_daemon_with(
    tag: &str,
    notifier: Arc<dyn gakode_daemon::Notifier>,
    settings: Option<Arc<SettingsHandle>>,
    chats_override: Option<Arc<dyn Chats>>,
) -> TestDaemon {
    let dir = make_dir(tag);
    let paths = test_paths(&dir);
    let settings = settings.unwrap_or_else(|| test_settings(serde_json::json!({}), vec![]));
    let chats = FakeChats::new();
    let attention = FakeAttention::new();
    let terminals = FakeTerminals::new();
    let projects = default_projects();
    let parts = DaemonParts {
        settings,
        models: default_registry(),
        projects: projects.clone(),
        chats: chats_override.unwrap_or_else(|| chats.clone()),
        attention: attention.clone(),
        terminals: terminals.clone(),
    };
    let shutdown = CancellationToken::new();
    let run_shutdown = shutdown.clone();
    let run_paths = paths.clone();
    let handle = tokio::spawn(async move {
        let _ = gakode_daemon::serve(run_paths, parts, run_shutdown, notifier).await;
    });
    wait_for_socket(&paths).await;
    // Give the background overview/notify tasks a chance to establish their watch
    // subscriptions before the test starts pushing state, so an update right after
    // this call is never silently seen as "already the initial state".
    tokio::time::sleep(Duration::from_millis(50)).await;
    TestDaemon {
        dir,
        paths,
        shutdown,
        chats,
        attention,
        projects,
        terminals,
        handle,
    }
}

async fn wait_for_socket(paths: &Paths) {
    for _ in 0..200 {
        if UnixStream::connect(paths.socket()).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("daemon socket never became ready");
}

pub async fn connect(paths: &Paths) -> UnixStream {
    UnixStream::connect(paths.socket())
        .await
        .expect("connect to daemon socket")
}

pub async fn hello(stream: &mut UnixStream, protocol: u32) -> ServerFrame {
    write_frame(
        stream,
        &ClientFrame::Hello {
            protocol,
            build: "test".to_string(),
            env: Default::default(),
        },
    )
    .await
    .unwrap();
    read_frame::<ServerFrame, _>(stream).await.unwrap().unwrap()
}

pub async fn hello_with_env(
    stream: &mut UnixStream,
    protocol: u32,
    env: std::collections::BTreeMap<String, String>,
) -> ServerFrame {
    write_frame(
        stream,
        &ClientFrame::Hello {
            protocol,
            build: "test".to_string(),
            env,
        },
    )
    .await
    .unwrap();
    read_frame::<ServerFrame, _>(stream).await.unwrap().unwrap()
}

pub async fn request(
    stream: &mut UnixStream,
    id: u64,
    req: gakode_contracts::ClientRequest,
) -> ServerFrame {
    write_frame(stream, &ClientFrame::Request { id, req })
        .await
        .unwrap();
    read_frame::<ServerFrame, _>(stream).await.unwrap().unwrap()
}

pub async fn send_request(stream: &mut UnixStream, id: u64, req: gakode_contracts::ClientRequest) {
    write_frame(stream, &ClientFrame::Request { id, req })
        .await
        .unwrap();
}

pub async fn read_one(stream: &mut UnixStream) -> ServerFrame {
    read_frame::<ServerFrame, _>(stream).await.unwrap().unwrap()
}
