use std::collections::BTreeMap;
use std::path::PathBuf;

use gakode_core::{AttentionId, ChatId, InputEvent, ProjectId, TermId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Catalog, ChatChange, ChatPush, DecideOutcome, Decision, ExecOutput, LogRecord, NewChat,
    OpenMode, Overview, Part, Row, ServiceError, TermFrame, TermOpen, ToolResult,
};

pub const PROTOCOL: u32 = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ClientFrame {
    Hello {
        protocol: u32,
        build: String,
        env: BTreeMap<String, String>,
    },
    Request {
        id: u64,
        req: ClientRequest,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServerFrame {
    Welcome {
        protocol: u32,
        build: String,
        exe: PathBuf,
        pid: u32,
    },
    Mismatch {
        protocol: u32,
        build: String,
        exe: PathBuf,
    },
    Response {
        id: u64,
        result: ClientResult,
    },
    Push {
        push: Push,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ClientResult {
    Ok { value: ClientResponse },
    Err { error: ServiceError },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ClientRequest {
    WatchOverview,
    Status,
    Reload,
    Shutdown {
        force: bool,
    },
    Catalog,
    Focus {
        chat: Option<ChatId>,
        active: bool,
    },
    ProjectOpen {
        root: PathBuf,
        mode: OpenMode,
    },
    ProjectClose {
        project: ProjectId,
    },
    ProjectRestart {
        project: ProjectId,
    },
    ProjectForget {
        project: ProjectId,
    },
    ProjectDiscover,
    ProjectExec {
        project: ProjectId,
        argv: Vec<String>,
        stdin: Option<String>,
    },
    ProjectTool {
        project: ProjectId,
        tool: String,
        args: Value,
    },
    ChatCreate {
        new: NewChat,
    },
    ChatWatch {
        chat: ChatId,
    },
    ChatUnwatch {
        chat: ChatId,
    },
    ChatHistory {
        chat: ChatId,
        before: u64,
    },
    ChatSend {
        chat: ChatId,
        input: Vec<Part>,
    },
    ChatCancel {
        chat: ChatId,
    },
    ChatTakeQueued {
        chat: ChatId,
        id: u64,
    },
    ChatUpdate {
        chat: ChatId,
        change: ChatChange,
    },
    ChatCompact {
        chat: ChatId,
    },
    ChatDelete {
        chat: ChatId,
    },
    Decide {
        id: AttentionId,
        decision: Decision,
    },
    TermOpen {
        open: TermOpen,
    },
    TermWatch {
        term: TermId,
        cols: u16,
        rows: u16,
    },
    TermUnwatch {
        term: TermId,
    },
    TermInput {
        term: TermId,
        event: InputEvent,
    },
    TermResize {
        term: TermId,
        cols: u16,
        rows: u16,
    },
    TermScrollback {
        term: TermId,
        from: u32,
        count: u16,
    },
    TermRename {
        term: TermId,
        title: String,
    },
    TermClose {
        term: TermId,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ClientResponse {
    Done,
    Project {
        id: ProjectId,
    },
    Paths {
        paths: Vec<PathBuf>,
    },
    Chat {
        id: ChatId,
    },
    Records {
        records: Vec<LogRecord>,
    },
    Exec {
        output: ExecOutput,
    },
    Tool {
        result: ToolResult,
    },
    Catalog {
        catalog: Catalog,
    },
    Term {
        id: TermId,
    },
    Rows {
        rows: Vec<Row>,
    },
    Decided {
        outcome: DecideOutcome,
    },
    Parts {
        parts: Vec<Part>,
    },
    Status {
        build: String,
        running_turns: u32,
        terminals: u32,
        clients: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Push {
    Overview { overview: Overview },
    Chat { chat: ChatId, item: ChatPush },
    Term { term: TermId, frame: TermFrame },
    TermExited { term: TermId, code: Option<i32> },
    Clipboard { text: String },
    Bell { term: TermId },
    Notice { level: NoticeLevel, text: String },
}
