use std::path::PathBuf;

use gakode_core::config::ModelRef;
use gakode_core::{ChatId, ProjectId};
use serde::{Deserialize, Serialize};

use crate::{AttentionItem, McpStatus, TermSummary, Usage};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub projects: Vec<ProjectSummary>,
    pub chats: Vec<ChatSummary>,
    pub attention: Vec<AttentionItem>,
    pub terminals: Vec<TermSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub id: ProjectId,
    pub root: PathBuf,
    pub name: String,
    pub state: ProjectState,
    pub jailed: bool,
    pub profile: String,
    pub mcp: Vec<McpStatus>,
    pub warnings: Vec<String>,
    pub last_used: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProjectState {
    Closed,
    Starting { since: u64, detail: String },
    Ready,
    Failed { failure: StartFailure },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartFailureKind {
    NoFlake,
    RootRefused,
    JailUnavailable,
    BadConfig,
    WorkerCrashed,
    Timeout,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartFailure {
    pub kind: StartFailureKind,
    pub message: String,
    pub can_open_unjailed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatSummary {
    pub id: ChatId,
    pub project: ProjectId,
    pub parent: Option<ChatId>,
    pub agent: String,
    pub profile: String,
    pub model: ModelRef,
    pub variant: Option<String>,
    pub title: String,
    pub state: ChatState,
    pub step: Option<String>,
    pub tasks_done: u32,
    pub tasks_total: u32,
    pub usage: Usage,
    pub context_percent: Option<u8>,
    pub context_tokens: Option<u64>,
    pub context_limit: Option<u64>,
    pub cost_usd: Option<f64>,
    pub cost_estimated: bool,
    pub auto_edit: bool,
    pub allow_all: bool,
    pub queued: u32,
    pub turn_started: Option<u64>,
    /// Working time of all finished prompts.
    pub worked_ms: u64,
    /// Final working time of the latest prompt; `None` while it runs or before the first one.
    pub last_worked_ms: Option<u64>,
    pub updated: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatState {
    Idle,
    Starting,
    Thinking,
    Responding,
    Tool,
    WaitingApproval,
    WaitingQuestion,
    WaitingAgents,
    RateLimited { until: Option<u64> },
    Compacting,
    Failed { message: String },
    Interrupted,
}
