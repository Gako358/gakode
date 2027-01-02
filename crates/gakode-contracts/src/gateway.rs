use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use gakode_core::config::ModelRef;
use gakode_core::{AttentionId, CallId, ChatId, ProjectId, TurnId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    AgentDef, ChatPush, ChatSnapshot, ChatSummary, LiveEvent, LogRecord, Part, ProjectSummary,
    Settings, ToolCall, ToolDisplay, ToolProgress, ToolResult, ToolSpec, ToolStatus, WorkerError,
    WorkerReady, WorkerRequest, WorkerResponse,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatKind {
    Primary,
    Sub,
}

#[derive(Clone, Debug)]
pub struct ToolCtx {
    pub project: ProjectId,
    pub root: PathBuf,
    pub chat: ChatId,
    pub root_chat: ChatId,
    pub turn: TurnId,
    pub kind: ChatKind,
    pub agent: String,
    pub profile: String,
    pub follow_up_active: bool,
    pub settings: Arc<Settings>,
}

#[async_trait]
pub trait ToolGateway: Send + Sync {
    async fn call(&self, ctx: &ToolCtx, call: ToolCall, cancel: CancellationToken) -> ToolResult;
    async fn tools(
        &self,
        project: &ProjectId,
        settings: &Settings,
        agent: &AgentDef,
        kind: ChatKind,
    ) -> Result<Arc<[ToolSpec]>, ServiceError>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum AttentionBody {
    Approval {
        tool: String,
        args: Value,
        preview: Option<ToolDisplay>,
        reason: Option<String>,
    },
    Question {
        question: String,
        options: Vec<QuestionOption>,
        allow_freeform: bool,
        /// Several options may be chosen; the answer then lists them one per line.
        #[serde(default)]
        multiple: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttentionItem {
    pub id: AttentionId,
    pub project: ProjectId,
    pub chat: ChatId,
    pub root_chat: ChatId,
    pub agent: String,
    pub call: CallId,
    pub at: u64,
    pub body: AttentionBody,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Decision {
    Allow,
    AllowAndRemember,
    Deny { reason: Option<String> },
    Answer { text: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecideOutcome {
    Applied,
    AlreadyResolved,
}

#[async_trait]
pub trait Attention: Send + Sync {
    fn watch(&self) -> watch::Receiver<Vec<AttentionItem>>;
    async fn decide(&self, id: &AttentionId, d: Decision) -> DecideOutcome;
    fn reevaluate(&self, root_chat: &ChatId);
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpenMode {
    Default,
    Unjailed { confirmed: bool },
}

#[async_trait]
pub trait Projects: Send + Sync {
    fn watch(&self) -> watch::Receiver<Vec<ProjectSummary>>;
    async fn open(&self, root: PathBuf, mode: OpenMode) -> Result<ProjectId, ServiceError>;
    async fn close(&self, id: &ProjectId) -> Result<(), ServiceError>;
    async fn restart(&self, id: &ProjectId) -> Result<(), ServiceError>;
    async fn forget(&self, id: &ProjectId) -> Result<(), ServiceError>;
    async fn discover(&self) -> Result<Vec<PathBuf>, ServiceError>;
    async fn worker(
        &self,
        id: &ProjectId,
        req: WorkerRequest,
        progress: Option<mpsc::Sender<ToolProgress>>,
        cancel: CancellationToken,
    ) -> Result<WorkerResponse, WorkerError>;
    async fn ready(&self, id: &ProjectId) -> Result<WorkerReady, WorkerError>;
    fn set_client_env(&self, env: BTreeMap<String, String>);
    async fn shutdown(&self);

    /// A ticket for releasing an idle jailed sandbox: `(worker generation,
    /// non-cleanup activity epoch)` as observed at the instant this is
    /// called. `None` unless the project is currently a live, `Ready`,
    /// jailed generation that is not already closing. Implementations with
    /// no sandbox to release keep the default.
    fn idle_ticket(&self, _id: &ProjectId) -> Option<(u64, u64)> {
        None
    }

    /// Claims the stop for `ticket` only if nothing has changed since it was
    /// issued: same generation and epoch, still `Ready`, jailed, not
    /// closing, with no pending/in-flight calls and no retained background
    /// job owners. `true` means the stop was claimed and started, never
    /// that the process has actually exited.
    fn stop_if_idle(&self, _id: &ProjectId, _ticket: (u64, u64)) -> bool {
        false
    }
}

#[async_trait]
pub trait Chats: Send + Sync {
    fn watch(&self) -> watch::Receiver<Vec<ChatSummary>>;
    async fn create(&self, new: NewChat) -> Result<ChatId, ServiceError>;
    async fn send(&self, chat: &ChatId, input: Vec<Part>) -> Result<(), ServiceError>;
    async fn cancel(&self, chat: &ChatId) -> Result<(), ServiceError>;
    async fn stop(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.cancel(chat).await
    }
    async fn take_queued(&self, _chat: &ChatId, _id: u64) -> Result<Vec<Part>, ServiceError> {
        Err(ServiceError::NotFound)
    }
    async fn update(&self, chat: &ChatId, change: ChatChange) -> Result<(), ServiceError>;
    async fn compact(&self, chat: &ChatId) -> Result<(), ServiceError>;
    async fn request_compaction(&self, chat: &ChatId, summary: String) -> Result<(), ServiceError>;
    async fn delete(&self, chat: &ChatId) -> Result<(), ServiceError>;
    async fn subscribe(
        &self,
        chat: &ChatId,
        limit: usize,
    ) -> Result<(ChatSnapshot, broadcast::Receiver<ChatPush>), ServiceError>;
    async fn history(
        &self,
        chat: &ChatId,
        before: u64,
        limit: usize,
    ) -> Result<Vec<LogRecord>, ServiceError>;
    async fn run_subagent(
        &self,
        parent: &ToolCtx,
        spawn: SpawnAgent,
        cancel: CancellationToken,
    ) -> Result<SubagentReport, ServiceError>;
    async fn set_tasks(&self, chat: &ChatId, board: TaskBoard) -> Result<(), ServiceError>;
    async fn tasks(&self, chat: &ChatId) -> Result<TaskBoard, ServiceError>;
    fn auto_edit(&self, root_chat: &ChatId) -> bool;
    fn allow_all(&self, root_chat: &ChatId) -> bool;
    fn notice(&self, chat: &ChatId, text: String);
    fn attention_resolved(
        &self,
        chat: &ChatId,
        id: AttentionId,
        tool: Option<String>,
        decision: Decision,
    );
    fn publish(&self, chat: &ChatId, event: LiveEvent);
    async fn shutdown(&self);
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewChat {
    pub project: ProjectId,
    pub agent: Option<String>,
    pub profile: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatChange {
    Title { title: String },
    Agent { agent: String },
    Profile { profile: String },
    AutoEdit { on: bool },
    AllowAll { on: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServiceError {
    #[error("not found")]
    NotFound,
    #[error("busy")]
    Busy,
    #[error("needs confirmation")]
    NeedsConfirmation,
    #[error("engine change")]
    EngineChange,
    #[error("denied: {message}")]
    Denied { message: String },
    #[error("invalid: {message}")]
    Invalid { message: String },
    #[error("failed: {message}")]
    Failed { message: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpawnAgent {
    pub agent: String,
    pub task: String,
    pub activity: Option<String>,
    pub chat_id: Option<ChatId>,
    pub model: Option<ModelRef>,
    pub variant: Option<String>,
    pub call: Option<CallId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentReport {
    pub chat: ChatId,
    pub text: String,
    pub status: ToolStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Done,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: u32,
    pub subject: String,
    pub description: Option<String>,
    pub priority: Priority,
    pub status: TaskStatus,
    pub blocked_by: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskBoard {
    pub tasks: Vec<TaskItem>,
    pub active_summary: Option<String>,
}
