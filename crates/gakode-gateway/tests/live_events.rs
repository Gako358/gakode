mod common;

use async_trait::async_trait;
use common::*;
use gakode_contracts::testing::{FakeChats, FakeProjects};
use gakode_contracts::{
    AgentMode, ChatPush, Chats, HookOutcome, LiveEvent, OpenMode, ProjectSummary, Projects,
    ServiceError, ToolCall, ToolGateway, ToolProgress, ToolResult, WorkerError, WorkerReady,
    WorkerRequest, WorkerResponse,
};
use gakode_core::{CallId, ProjectId};
use gakode_gateway::Gateway;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

fn call(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: "p".into(),
        name: name.into(),
        args,
    }
}

/// A `Projects` double that, unlike `testing::FakeProjects`, actually drives the progress
/// channel given to `worker()`, so the gateway's forwarding of `ToolProgress` can be observed.
struct ProgressProjects;

#[async_trait]
impl Projects for ProgressProjects {
    fn watch(&self) -> watch::Receiver<Vec<ProjectSummary>> {
        watch::channel(Vec::new()).1
    }
    async fn open(&self, root: PathBuf, _mode: OpenMode) -> Result<ProjectId, ServiceError> {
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
    async fn discover(&self) -> Result<Vec<PathBuf>, ServiceError> {
        Ok(Vec::new())
    }
    async fn worker(
        &self,
        _id: &ProjectId,
        req: WorkerRequest,
        progress: Option<mpsc::Sender<ToolProgress>>,
        _cancel: CancellationToken,
    ) -> Result<WorkerResponse, WorkerError> {
        match req {
            WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
                outcome: HookOutcome::default(),
            }),
            WorkerRequest::Tool { .. } => {
                if let Some(tx) = progress {
                    let _ = tx
                        .send(ToolProgress {
                            text: "halfway".into(),
                        })
                        .await;
                }
                Ok(WorkerResponse::Tool {
                    result: ToolResult::text("done"),
                })
            }
            _ => Ok(WorkerResponse::Done),
        }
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

async fn next_live_event(rx: &mut tokio::sync::broadcast::Receiver<ChatPush>) -> LiveEvent {
    loop {
        match rx.recv().await.expect("a push") {
            ChatPush::Live { event } => return event,
            _ => continue,
        }
    }
}

#[tokio::test]
async fn tool_running_is_published_for_a_worker_tool() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let gateway = Gateway::new(Arc::new(ProgressProjects));
    let fake_chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = fake_chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");
    let (_, mut rx) = fake_chats.subscribe(&ctx.chat, 0).await.unwrap();

    let path = ctx.root.join("src/lib.rs");
    let r = gateway
        .call(
            &ctx,
            call("gakode__read_file", json!({"path": path.to_string_lossy()})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, gakode_contracts::ToolStatus::Ok));

    match next_live_event(&mut rx).await {
        LiveEvent::ToolRunning { name, detail, .. } => {
            assert_eq!(name, "gakode__read_file");
            assert!(detail.contains("Reading lib.rs"));
        }
        other => panic!("expected ToolRunning, got {other:?}"),
    }
}

#[tokio::test]
async fn tool_running_is_published_for_a_daemon_side_tool() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), echo_handler());
    let gateway = Gateway::new(projects);
    let fake_chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = fake_chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");
    let (_, mut rx) = fake_chats.subscribe(&ctx.chat, 0).await.unwrap();

    let r = gateway
        .call(
            &ctx,
            call("gakode__compact_chat", json!({"summary": "s"})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, gakode_contracts::ToolStatus::Ok));

    match next_live_event(&mut rx).await {
        LiveEvent::ToolRunning { name, .. } => assert_eq!(name, "gakode__compact_chat"),
        other => panic!("expected ToolRunning, got {other:?}"),
    }
}

#[tokio::test]
async fn tool_progress_from_the_worker_is_published_while_a_call_runs() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let gateway = Gateway::new(Arc::new(ProgressProjects));
    let fake_chats = FakeChats::new();
    let chats_dyn: Arc<dyn Chats> = fake_chats.clone();
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");
    let (_, mut rx) = fake_chats.subscribe(&ctx.chat, 0).await.unwrap();

    let r = gateway
        .call(
            &ctx,
            call("gakode__bg_job", json!({"action": "list"})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, gakode_contracts::ToolStatus::Ok));

    // ToolRunning comes first, then the worker's progress message.
    assert!(matches!(
        next_live_event(&mut rx).await,
        LiveEvent::ToolRunning { .. }
    ));
    match next_live_event(&mut rx).await {
        LiveEvent::ToolProgress { text, .. } => assert_eq!(text, "halfway"),
        other => panic!("expected ToolProgress, got {other:?}"),
    }
}
