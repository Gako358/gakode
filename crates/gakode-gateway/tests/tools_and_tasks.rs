mod common;

use async_trait::async_trait;
use common::*;
use gakode_contracts::testing::FakeProjects;
use gakode_contracts::{
    AgentMode, ChatChange, ChatKind, ChatPush, ChatSnapshot, ChatSummary, Chats, Decision,
    LiveEvent, LogRecord, NewChat, Part, ServiceError, SpawnAgent, SubagentReport, TaskBoard,
    ToolCall, ToolCtx, ToolGateway, ToolSpec, ToolStatus,
};
use gakode_core::{AttentionId, CallId, ChatId, ProjectId};
use gakode_gateway::Gateway;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

fn call(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: "p".into(),
        name: name.into(),
        args,
    }
}

#[tokio::test]
async fn a_sub_agent_never_sees_spawn_agent() {
    let agents = vec![
        agent("lead", AgentMode::Primary, &[], &[]),
        agent("worker", AgentMode::Subagent, &[], &["lead"]),
    ];
    let settings = settings(json!({}), agents);
    let worker_specs = vec![ToolSpec {
        name: "gakode__read_file".into(),
        description: String::new(),
        input_schema: json!({}),
    }];
    let projects = FakeProjects::new(ready_with(worker_specs), echo_handler());
    let gateway = Gateway::new(projects);
    let lead = settings.assets.agents.get("lead").unwrap();
    let project = ProjectId::from_root(Path::new("/tmp/gateway-tools-test"));

    let primary = gateway
        .tools(&project, &settings, lead, ChatKind::Primary)
        .await
        .unwrap();
    assert!(primary.iter().any(|t| t.name == "gakode__spawn_agent"));

    let sub = gateway
        .tools(&project, &settings, lead, ChatKind::Sub)
        .await
        .unwrap();
    assert!(!sub.iter().any(|t| t.name == "gakode__spawn_agent"));
    assert!(sub.iter().any(|t| t.name == "gakode__read_file"));
}

fn assert_arrays_have_items(tool: &str, schema: &serde_json::Value) {
    match schema {
        serde_json::Value::Object(map) => {
            if map.get("type") == Some(&json!("array")) {
                assert!(
                    map.contains_key("items"),
                    "{tool}: OpenAI models reject an array schema without items: {schema}"
                );
            }
            map.values().for_each(|v| assert_arrays_have_items(tool, v));
        }
        serde_json::Value::Array(values) => values
            .iter()
            .for_each(|v| assert_arrays_have_items(tool, v)),
        _ => {}
    }
}

#[tokio::test]
async fn own_tool_schemas_declare_items_for_every_array() {
    let settings = settings(json!({}), vec![agent("lead", AgentMode::Primary, &[], &[])]);
    let gateway = Gateway::new(FakeProjects::new(ready_with(vec![]), echo_handler()));
    let lead = settings.assets.agents.get("lead").unwrap();
    let project = ProjectId::from_root(Path::new("/tmp/gateway-tools-test"));

    let tools = gateway
        .tools(&project, &settings, lead, ChatKind::Primary)
        .await
        .unwrap();

    assert!(tools.iter().any(|t| t.name == "gakode__task"));
    for tool in tools.iter() {
        assert_arrays_have_items(&tool.name, &tool.input_schema);
    }
}

/// A minimal `Chats` double that actually persists the task board between calls, unlike
/// `testing::FakeChats` whose `tasks()` always answers the default board.
struct BoardChats {
    board: Mutex<TaskBoard>,
}

impl BoardChats {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            board: Mutex::new(TaskBoard::default()),
        })
    }
}

#[async_trait]
impl Chats for BoardChats {
    fn watch(&self) -> watch::Receiver<Vec<ChatSummary>> {
        watch::channel(Vec::new()).1
    }
    async fn create(&self, _new: NewChat) -> Result<ChatId, ServiceError> {
        Ok(ChatId::new())
    }
    async fn send(&self, _chat: &ChatId, _input: Vec<Part>) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn cancel(&self, _chat: &ChatId) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn update(&self, _chat: &ChatId, _change: ChatChange) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn compact(&self, _chat: &ChatId) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn request_compaction(
        &self,
        _chat: &ChatId,
        _summary: String,
    ) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn delete(&self, _chat: &ChatId) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn subscribe(
        &self,
        _chat: &ChatId,
        _limit: usize,
    ) -> Result<(ChatSnapshot, broadcast::Receiver<ChatPush>), ServiceError> {
        Err(ServiceError::NotFound)
    }
    async fn history(
        &self,
        _chat: &ChatId,
        _before: u64,
        _limit: usize,
    ) -> Result<Vec<LogRecord>, ServiceError> {
        Ok(Vec::new())
    }
    async fn run_subagent(
        &self,
        _parent: &ToolCtx,
        _spawn: SpawnAgent,
        _cancel: CancellationToken,
    ) -> Result<SubagentReport, ServiceError> {
        Err(ServiceError::NotFound)
    }
    async fn set_tasks(&self, _chat: &ChatId, board: TaskBoard) -> Result<(), ServiceError> {
        *self.board.lock().unwrap() = board;
        Ok(())
    }
    async fn tasks(&self, _chat: &ChatId) -> Result<TaskBoard, ServiceError> {
        Ok(self.board.lock().unwrap().clone())
    }
    fn auto_edit(&self, _root_chat: &ChatId) -> bool {
        false
    }
    fn allow_all(&self, _root_chat: &ChatId) -> bool {
        false
    }
    fn notice(&self, _chat: &ChatId, _text: String) {}
    fn attention_resolved(
        &self,
        _chat: &ChatId,
        _id: AttentionId,
        _tool: Option<String>,
        _decision: Decision,
    ) {
    }
    fn publish(&self, _chat: &ChatId, _event: LiveEvent) {}
    async fn shutdown(&self) {}
}

#[tokio::test]
async fn task_operations_cover_the_whole_lifecycle() {
    let agents = vec![agent("lead", AgentMode::Primary, &[], &[])];
    let settings = settings(json!({}), agents);
    let projects = FakeProjects::new(ready_empty(), echo_handler());
    let gateway = Gateway::new(projects);
    let chats = BoardChats::new();
    let chats_dyn: Arc<dyn Chats> = chats;
    gateway.set_chats(Arc::downgrade(&chats_dyn));
    let ctx = ctx(&settings, "lead");

    let plan = call(
        "gakode__task",
        json!({"op": "plan", "tasks": [{"subject": "first"}, {"subject": "second", "blocked_by": [1]}]}),
    );
    let r = gateway.call(&ctx, plan, CancellationToken::new()).await;
    assert!(matches!(r.status, ToolStatus::Ok));

    let r = gateway
        .call(
            &ctx,
            call("gakode__task", json!({"op": "start", "id": 2})),
            CancellationToken::new(),
        )
        .await;
    assert!(
        result_text(&r).contains("blocked"),
        "task 2 is blocked by task 1"
    );

    let r = gateway
        .call(
            &ctx,
            call("gakode__task", json!({"op": "complete", "id": 1})),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(r.status, ToolStatus::Ok));

    let r = gateway
        .call(
            &ctx,
            call("gakode__task", json!({"op": "start", "id": 2})),
            CancellationToken::new(),
        )
        .await;
    assert!(
        result_text(&r).contains('~'),
        "task 2 must now be in progress"
    );

    let r = gateway
        .call(
            &ctx,
            call("gakode__task", json!({"op": "delete", "id": 1})),
            CancellationToken::new(),
        )
        .await;
    assert!(!result_text(&r).contains("#1 "));

    let r = gateway
        .call(
            &ctx,
            call("gakode__task", json!({"op": "clear"})),
            CancellationToken::new(),
        )
        .await;
    assert!(result_text(&r).contains("no tasks"));
}
