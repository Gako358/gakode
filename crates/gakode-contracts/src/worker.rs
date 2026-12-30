use std::collections::BTreeMap;
use std::path::PathBuf;

use gakode_core::config::{HookDef, HookKind, McpServerDef};
use gakode_core::{ChatId, ProjectId};
use serde::{Deserialize, Serialize};

use crate::{HookInput, HookOutcome, ToolCall, ToolDisplay, ToolResult, ToolSpec};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ToWorker {
    Init { init: WorkerInit },
    Request { id: u64, req: WorkerRequest },
    Cancel { id: u64 },
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkerInit {
    pub protocol: u32,
    pub project: ProjectId,
    pub root: PathBuf,
    pub jailed: bool,
    pub hooks: BTreeMap<String, HookDef>,
    pub mcp: BTreeMap<String, McpServerDef>,
    pub output_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum FromWorker {
    Ready { ready: WorkerReady },
    Progress { id: u64, progress: ToolProgress },
    Response { id: u64, response: WorkerResponse },
    Error { id: u64, error: WorkerError },
    ToolsChanged { tools: Vec<ToolSpec> },
    Notice { text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextFile {
    pub path: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McpStatus {
    pub name: String,
    pub ok: bool,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkerReady {
    pub protocol: u32,
    pub tools: Vec<ToolSpec>,
    pub mcp: Vec<McpStatus>,
    pub agents_md: Vec<ContextFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum WorkerRequest {
    Tool {
        chat: ChatId,
        call: ToolCall,
        confine: bool,
    },
    Preview {
        call: ToolCall,
    },
    Hooks {
        kind: HookKind,
        input: HookInput,
    },
    Exec {
        argv: Vec<String>,
        stdin: Option<String>,
        timeout_ms: u64,
        max_bytes: usize,
    },
    Context,
    EndChat {
        chat: ChatId,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum WorkerResponse {
    Tool { result: ToolResult },
    Preview { display: Option<ToolDisplay> },
    Hooks { outcome: HookOutcome },
    Exec { output: ExecOutput },
    Context { files: Vec<ContextFile> },
    Done,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExecOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolProgress {
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerError {
    Cancelled,
    Timeout,
    Crashed { message: String },
    Invalid { message: String },
}
