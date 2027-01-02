use std::io;
use std::path::PathBuf;

use gakode_core::config::ModelRef;
use gakode_core::{AttentionId, CallId, ChatId, ProjectId, TurnId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    ChatChange, ChatSummary, Decision, EngineKind, Message, RateLimit, TaskBoard, ToolStatus, Usage,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub v: u32,
    pub seq: u64,
    pub at: u64,
    pub body: LogBody,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum LogBody {
    ChatCreated {
        project: ProjectId,
        root: PathBuf,
        agent: String,
        profile: String,
        engine: EngineKind,
        parent: Option<ChatId>,
        title: String,
    },
    Changed {
        change: ChatChange,
    },
    Prompt {
        system_blob: String,
        tools_blob: String,
    },
    TurnStarted {
        turn: TurnId,
        model: ModelRef,
        variant: Option<String>,
        command: Option<String>,
    },
    Message {
        turn: TurnId,
        message: Message,
    },
    AttentionResolved {
        id: AttentionId,
        tool: Option<String>,
        decision: Decision,
    },
    Usage {
        turn: TurnId,
        usage: Usage,
        cost_usd: Option<f64>,
        context_tokens: Option<u64>,
    },
    Tasks {
        board: TaskBoard,
    },
    EngineState {
        state: Value,
    },
    Compaction {
        summary: String,
    },
    Notice {
        text: String,
    },
    TurnFinished {
        turn: TurnId,
        outcome: FinishKind,
        error: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishKind {
    Completed,
    Cancelled,
    Failed,
    Interrupted,
}

pub trait ChatStore: Send + Sync {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord>;
    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord>;
    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>>;
    fn list(&self) -> io::Result<Vec<ChatId>>;
    fn delete(&self, chat: &ChatId) -> io::Result<()>;
    fn put_blob(&self, chat: &ChatId, data: &[u8]) -> io::Result<String>;
    fn get_blob(&self, chat: &ChatId, sha: &str) -> io::Result<Vec<u8>>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub id: u64,
    pub text: String,
    pub images: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    ToolCallDelta {
        name: String,
        json: String,
    },
    StepReset,
    ToolRunning {
        call: CallId,
        name: String,
        detail: String,
    },
    ToolProgress {
        call: CallId,
        text: String,
    },
    RateLimit {
        limit: RateLimit,
    },
    Queue {
        items: Vec<QueuedPrompt>,
    },
    AgentStarted {
        call: CallId,
        chat: ChatId,
    },
    AgentProgress {
        call: CallId,
        steps: u32,
        context_used: Option<u64>,
        context_limit: Option<u64>,
    },
    ToolDone {
        call: CallId,
        status: ToolStatus,
        duration_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ChatPush {
    Record { record: LogRecord },
    Live { event: LiveEvent },
    Reset { snapshot: ChatSnapshot },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatSnapshot {
    pub summary: ChatSummary,
    pub records: Vec<LogRecord>,
    pub more_before: Option<u64>,
    pub live_text: String,
    pub live_reasoning: String,
}
