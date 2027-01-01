#![allow(dead_code)]

use gakode_contracts::testing::{test_ctx, test_settings};
use gakode_contracts::{
    AgentDef, AgentMode, ChatChange, ChatPush, ChatSnapshot, ChatSummary, Chats, Decision,
    ExecOutput, HookOutcome, LiveEvent, LogRecord, NewChat, Part, ServiceError, Settings,
    SpawnAgent, SubagentReport, TaskBoard, ToolContent, ToolCtx, ToolResult, ToolSpec, WorkerError,
    WorkerReady, WorkerRequest, WorkerResponse,
};
use gakode_core::config::ApprovalMode;
use gakode_core::{AttentionId, ChatId};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

pub fn ready_with(tools: Vec<ToolSpec>) -> WorkerReady {
    WorkerReady {
        protocol: 1,
        tools,
        mcp: Vec::new(),
        agents_md: Vec::new(),
    }
}

pub fn ready_empty() -> WorkerReady {
    ready_with(Vec::new())
}

pub fn agent(name: &str, mode: AgentMode, disabled: &[&str], spawnable_by: &[&str]) -> AgentDef {
    AgentDef {
        name: name.to_string(),
        mode,
        description: String::new(),
        disabled_tools: disabled.iter().map(|s| s.to_string()).collect(),
        spawnable_by: spawnable_by.iter().map(|s| s.to_string()).collect(),
        prompt: String::new(),
    }
}

pub fn settings(config: Value, agents: Vec<AgentDef>) -> Arc<Settings> {
    test_settings(config, agents).current()
}

pub fn ctx(settings: &Arc<Settings>, agent: &str) -> ToolCtx {
    test_ctx(settings.clone(), agent)
}

pub fn empty_outcome() -> HookOutcome {
    HookOutcome {
        approval: None,
        reject: None,
        follow_up: None,
        system_messages: Vec::new(),
        additional_context: Vec::new(),
        notices: Vec::new(),
    }
}

pub fn outcome_with(mode: ApprovalMode) -> HookOutcome {
    HookOutcome {
        approval: Some(mode),
        ..empty_outcome()
    }
}

pub fn result_text(r: &ToolResult) -> String {
    r.content
        .iter()
        .map(|c| match c {
            ToolContent::Text { text } => text.clone(),
            ToolContent::Image { .. } => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn echo_handler()
-> impl Fn(&WorkerRequest) -> Result<WorkerResponse, WorkerError> + Send + Sync + 'static {
    |req| match req {
        WorkerRequest::Hooks { .. } => Ok(WorkerResponse::Hooks {
            outcome: empty_outcome(),
        }),
        WorkerRequest::Preview { .. } => Ok(WorkerResponse::Preview { display: None }),
        WorkerRequest::Tool { call, .. } => Ok(WorkerResponse::Tool {
            result: ToolResult::text(call.name.clone()),
        }),
        WorkerRequest::Exec { .. } => Ok(WorkerResponse::Exec {
            output: ExecOutput {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                truncated: false,
            },
        }),
        WorkerRequest::Context => Ok(WorkerResponse::Context { files: Vec::new() }),
        WorkerRequest::EndChat { .. } => Ok(WorkerResponse::Done),
    }
}

/// A `Chats` double that, unlike `testing::FakeChats`, records `notice()` calls and persists the
/// task board between calls, for tests that need to observe either.
pub struct RecordingChats {
    board: Mutex<TaskBoard>,
    auto_edit: Mutex<bool>,
    subagent: Mutex<Result<SubagentReport, ServiceError>>,
    subagent_calls: Mutex<u32>,
    last_spawn: Mutex<Option<SpawnAgent>>,
    notices: Mutex<Vec<(ChatId, String)>>,
}

impl RecordingChats {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            board: Mutex::new(TaskBoard::default()),
            auto_edit: Mutex::new(false),
            subagent: Mutex::new(Err(ServiceError::NotFound)),
            subagent_calls: Mutex::new(0),
            last_spawn: Mutex::new(None),
            notices: Mutex::new(Vec::new()),
        })
    }

    pub fn set_auto_edit(&self, on: bool) {
        *self.auto_edit.lock().unwrap() = on;
    }

    pub fn set_subagent(&self, report: Result<SubagentReport, ServiceError>) {
        *self.subagent.lock().unwrap() = report;
    }

    pub fn subagent_calls(&self) -> u32 {
        *self.subagent_calls.lock().unwrap()
    }

    pub fn last_spawn(&self) -> Option<SpawnAgent> {
        self.last_spawn.lock().unwrap().clone()
    }

    pub fn notices(&self) -> Vec<(ChatId, String)> {
        self.notices.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Chats for RecordingChats {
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
        spawn: SpawnAgent,
        _cancel: CancellationToken,
    ) -> Result<SubagentReport, ServiceError> {
        *self.subagent_calls.lock().unwrap() += 1;
        *self.last_spawn.lock().unwrap() = Some(spawn);
        self.subagent.lock().unwrap().clone()
    }
    async fn set_tasks(&self, _chat: &ChatId, board: TaskBoard) -> Result<(), ServiceError> {
        *self.board.lock().unwrap() = board;
        Ok(())
    }
    async fn tasks(&self, _chat: &ChatId) -> Result<TaskBoard, ServiceError> {
        Ok(self.board.lock().unwrap().clone())
    }
    fn auto_edit(&self, _root_chat: &ChatId) -> bool {
        *self.auto_edit.lock().unwrap()
    }
    fn allow_all(&self, _root_chat: &ChatId) -> bool {
        false
    }
    fn notice(&self, chat: &ChatId, text: String) {
        self.notices.lock().unwrap().push((chat.clone(), text));
    }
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
