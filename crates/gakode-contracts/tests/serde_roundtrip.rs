use std::collections::BTreeMap;
use std::path::PathBuf;

use gakode_contracts::*;
use gakode_core::config::ModelRef;
use gakode_core::{AttentionId, CallId, ChatId, ProjectId, TermId, TurnId};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn roundtrip<T>(value: T)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded = serde_json::to_value(&value).expect("serialize");
    let decoded: T = serde_json::from_value(encoded).expect("deserialize");
    assert_eq!(value, decoded);
}

fn roundtrip_all<T>(values: Vec<T>)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    for value in values {
        roundtrip(value);
    }
}

fn sample_call() -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: "call_1".into(),
        name: "gakode__read_file".into(),
        args: json!({}),
    }
}

fn sample_tool_result() -> ToolResult {
    ToolResult::text("ok")
}

fn sample_tool_spec() -> ToolSpec {
    ToolSpec {
        name: "gakode__read_file".into(),
        description: "reads a file".into(),
        input_schema: json!({}),
    }
}

fn sample_mcp_status() -> McpStatus {
    McpStatus {
        name: "gh".into(),
        ok: true,
        message: None,
    }
}

fn sample_context_file() -> ContextFile {
    ContextFile {
        path: "AGENTS.md".into(),
        text: "hello".into(),
    }
}

fn sample_worker_ready() -> WorkerReady {
    WorkerReady {
        protocol: PROTOCOL,
        tools: vec![sample_tool_spec()],
        mcp: vec![sample_mcp_status()],
        agents_md: vec![sample_context_file()],
    }
}

fn sample_exec_output() -> ExecOutput {
    ExecOutput {
        exit_code: Some(0),
        stdout: "out".into(),
        stderr: String::new(),
        truncated: false,
    }
}

fn sample_hook_input() -> HookInput {
    HookInput {
        session_id: "p-abc".into(),
        chat_id: "c-abc".into(),
        parent_chat_id: None,
        agent: "lead".into(),
        tool: Some("gakode__spawn_agent".into()),
        tool_name: Some("spawn_agent".into()),
        server: Some("gakode".into()),
        tool_call_id: Some("t-abc".into()),
        tool_input: Some(json!({})),
        tool_response: Some("...".into()),
        follow_up_active: false,
    }
}

fn sample_hook_outcome() -> HookOutcome {
    HookOutcome::default()
}

fn sample_task_board() -> TaskBoard {
    TaskBoard {
        tasks: vec![TaskItem {
            id: 1,
            subject: "do it".into(),
            description: None,
            priority: Priority::Medium,
            status: TaskStatus::Pending,
            blocked_by: Vec::new(),
        }],
        active_summary: None,
    }
}

fn sample_message() -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text { text: "hi".into() }],
    }
}

fn sample_usage() -> Usage {
    Usage {
        input: 1,
        output: 2,
        cache_read: 0,
        cache_write: 0,
    }
}

fn sample_chat_summary() -> ChatSummary {
    gakode_contracts::testing::chat_summary("c-1", ChatState::Idle)
}

fn sample_project_summary() -> ProjectSummary {
    gakode_contracts::testing::project_summary("demo", ProjectState::Ready)
}

fn sample_attention_item() -> AttentionItem {
    AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from_root(std::path::Path::new("/tmp/demo")),
        chat: ChatId::new(),
        root_chat: ChatId::new(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 0,
        body: AttentionBody::Question {
            question: "continue?".into(),
            options: vec![QuestionOption {
                label: "yes".into(),
                description: None,
            }],
            allow_freeform: false,
            multiple: false,
        },
    }
}

fn sample_term_frame() -> TermFrame {
    TermFrame {
        rev: 1,
        full: true,
        cols: 80,
        rows: 24,
        changed: vec![Row {
            y: 0,
            runs: vec![Run {
                text: "hi".into(),
                cells: 2,
                style: Style {
                    fg: Some(Color::Index(1)),
                    bg: Some(Color::Rgb(1, 2, 3)),
                    attrs: 0,
                },
            }],
        }],
        cursor: Some(Cursor {
            row: 0,
            col: 0,
            shape: CursorShape::Block,
        }),
        mouse: false,
        title: "shell".into(),
        scrollback: 0,
    }
}

#[test]
fn messages_enums_roundtrip() {
    roundtrip_all(vec![Role::User, Role::Assistant]);
    roundtrip_all(vec![
        ToolStatus::Ok,
        ToolStatus::Error,
        ToolStatus::Denied,
        ToolStatus::Cancelled,
        ToolStatus::Interrupted,
    ]);
    roundtrip_all(vec![
        ToolContent::Text { text: "hi".into() },
        ToolContent::Image {
            media_type: "image/png".into(),
            data: "YQ==".into(),
        },
    ]);
    roundtrip_all(vec![
        ToolDisplay::Diff {
            path: "a.rs".into(),
            unified: "@@".into(),
        },
        ToolDisplay::Exec {
            exit_code: Some(0),
            duration_ms: 1,
        },
        ToolDisplay::Agent {
            chat: ChatId::new(),
        },
    ]);
    roundtrip_all(vec![EngineKind::Native, EngineKind::ClaudeCode]);
    roundtrip_all(vec![
        Part::Text { text: "hi".into() },
        Part::Image {
            media_type: "image/png".into(),
            data: "YQ==".into(),
        },
        Part::Reasoning {
            text: "because".into(),
            opaque: None,
        },
        Part::ToolCall {
            call: sample_call(),
        },
        Part::ToolOutput {
            call_id: CallId::new(),
            provider_id: "call_1".into(),
            result: sample_tool_result(),
        },
    ]);
    roundtrip(sample_message());
    roundtrip(sample_usage());
}

#[test]
fn gateway_enums_roundtrip() {
    roundtrip_all(vec![
        AttentionBody::Approval {
            tool: "gakode__write_file".into(),
            args: json!({}),
            preview: None,
            reason: None,
        },
        AttentionBody::Question {
            question: "continue?".into(),
            options: vec![QuestionOption {
                label: "yes".into(),
                description: Some("do it".into()),
            }],
            allow_freeform: true,
            multiple: false,
        },
    ]);
    roundtrip_all(vec![
        Decision::Allow,
        Decision::AllowAndRemember,
        Decision::Deny {
            reason: Some("no".into()),
        },
        Decision::Answer { text: "ok".into() },
    ]);
    roundtrip_all(vec![DecideOutcome::Applied, DecideOutcome::AlreadyResolved]);
    roundtrip_all(vec![
        OpenMode::Default,
        OpenMode::Unjailed { confirmed: true },
    ]);
    roundtrip_all(vec![
        ChatChange::Title { title: "x".into() },
        ChatChange::Agent {
            agent: "lead".into(),
        },
        ChatChange::Profile {
            profile: "default".into(),
        },
        ChatChange::AutoEdit { on: true },
        ChatChange::AllowAll { on: true },
    ]);
    roundtrip_all(vec![
        ServiceError::NotFound,
        ServiceError::Busy,
        ServiceError::NeedsConfirmation,
        ServiceError::EngineChange,
        ServiceError::Denied {
            message: "no".into(),
        },
        ServiceError::Invalid {
            message: "bad".into(),
        },
        ServiceError::Failed {
            message: "oops".into(),
        },
    ]);
    roundtrip_all(vec![Priority::High, Priority::Medium, Priority::Low]);
    roundtrip_all(vec![
        TaskStatus::Pending,
        TaskStatus::InProgress,
        TaskStatus::Done,
    ]);
    roundtrip(sample_task_board());
    roundtrip(sample_attention_item());
}

#[test]
fn hooks_roundtrip() {
    roundtrip(sample_hook_input());
    roundtrip(sample_hook_outcome());
}

#[test]
fn worker_enums_roundtrip() {
    let init = WorkerInit {
        protocol: PROTOCOL,
        project: ProjectId::from_root(std::path::Path::new("/tmp/demo")),
        root: PathBuf::from("/tmp/demo"),
        jailed: true,
        hooks: BTreeMap::new(),
        mcp: BTreeMap::new(),
        output_bytes: 50_000,
    };
    roundtrip_all(vec![
        ToWorker::Init { init: init.clone() },
        ToWorker::Request {
            id: 1,
            req: WorkerRequest::Context,
        },
        ToWorker::Cancel { id: 1 },
        ToWorker::Shutdown,
    ]);
    roundtrip_all(vec![
        FromWorker::Ready {
            ready: sample_worker_ready(),
        },
        FromWorker::Progress {
            id: 1,
            progress: ToolProgress {
                text: "working".into(),
            },
        },
        FromWorker::Response {
            id: 1,
            response: WorkerResponse::Done,
        },
        FromWorker::Error {
            id: 1,
            error: WorkerError::Timeout,
        },
        FromWorker::ToolsChanged {
            tools: vec![sample_tool_spec()],
        },
        FromWorker::Notice { text: "hi".into() },
    ]);
    roundtrip_all(vec![
        WorkerRequest::Tool {
            chat: ChatId::new(),
            call: sample_call(),
            confine: true,
        },
        WorkerRequest::Preview {
            call: sample_call(),
        },
        WorkerRequest::Hooks {
            kind: gakode_core::config::HookKind::PreToolCall,
            input: sample_hook_input(),
        },
        WorkerRequest::Exec {
            argv: vec!["echo".into()],
            stdin: None,
            timeout_ms: 1000,
            max_bytes: 1024,
        },
        WorkerRequest::Context,
        WorkerRequest::EndChat {
            chat: ChatId::new(),
        },
    ]);
    roundtrip_all(vec![
        WorkerResponse::Tool {
            result: sample_tool_result(),
        },
        WorkerResponse::Preview { display: None },
        WorkerResponse::Hooks {
            outcome: sample_hook_outcome(),
        },
        WorkerResponse::Exec {
            output: sample_exec_output(),
        },
        WorkerResponse::Context {
            files: vec![sample_context_file()],
        },
        WorkerResponse::Done,
    ]);
    roundtrip_all(vec![
        WorkerError::Cancelled,
        WorkerError::Timeout,
        WorkerError::Crashed {
            message: "boom".into(),
        },
        WorkerError::Invalid {
            message: "bad".into(),
        },
    ]);
}

#[test]
fn chat_log_enums_roundtrip() {
    let turn = TurnId::new();
    roundtrip_all(vec![
        LogBody::ChatCreated {
            project: ProjectId::from_root(std::path::Path::new("/tmp/demo")),
            root: PathBuf::from("/tmp/demo"),
            agent: "lead".into(),
            profile: "default".into(),
            engine: EngineKind::Native,
            parent: None,
            title: "demo".into(),
        },
        LogBody::Changed {
            change: ChatChange::AutoEdit { on: true },
        },
        LogBody::Prompt {
            system_blob: "sha256:1".into(),
            tools_blob: "sha256:2".into(),
        },
        LogBody::TurnStarted {
            turn: turn.clone(),
            model: ModelRef {
                provider: "anthropic".into(),
                model: "claude-opus".into(),
            },
            variant: None,
            command: None,
        },
        LogBody::Message {
            turn: turn.clone(),
            message: sample_message(),
        },
        LogBody::AttentionResolved {
            id: AttentionId::new(),
            tool: None,
            decision: Decision::Allow,
        },
        LogBody::Usage {
            turn: turn.clone(),
            usage: sample_usage(),
            cost_usd: Some(0.01),
            context_tokens: Some(10),
        },
        LogBody::Tasks {
            board: sample_task_board(),
        },
        LogBody::EngineState {
            state: json!({"session_id": "abc"}),
        },
        LogBody::Compaction {
            summary: "summary".into(),
        },
        LogBody::Notice {
            text: "note".into(),
        },
        LogBody::TurnFinished {
            turn,
            outcome: FinishKind::Completed,
            error: None,
        },
    ]);
    roundtrip_all(vec![
        FinishKind::Completed,
        FinishKind::Cancelled,
        FinishKind::Failed,
        FinishKind::Interrupted,
    ]);
    roundtrip_all(vec![
        LiveEvent::TextDelta { text: "hi".into() },
        LiveEvent::ReasoningDelta {
            text: "because".into(),
        },
        LiveEvent::ToolCallDelta {
            name: "read_file".into(),
            json: "{}".into(),
        },
        LiveEvent::StepReset,
        LiveEvent::ToolRunning {
            call: CallId::new(),
            name: "read_file".into(),
            detail: "a.rs".into(),
        },
        LiveEvent::ToolProgress {
            call: CallId::new(),
            text: "working".into(),
        },
        LiveEvent::RateLimit {
            limit: RateLimit {
                label: "requests".into(),
                used_percent: Some(10.0),
                resets_at: None,
            },
        },
        LiveEvent::Queue {
            items: vec![QueuedPrompt {
                id: 1,
                text: "do it".into(),
                images: 0,
            }],
        },
        LiveEvent::AgentStarted {
            call: CallId::new(),
            chat: ChatId::new(),
        },
        LiveEvent::AgentProgress {
            call: CallId::new(),
            steps: 2,
            context_used: Some(10),
            context_limit: Some(100),
        },
        LiveEvent::ToolDone {
            call: CallId::new(),
            status: ToolStatus::Ok,
            duration_ms: 42,
        },
    ]);
    roundtrip(QueuedPrompt {
        id: 1,
        text: "do it".into(),
        images: 0,
    });
    let record = LogRecord {
        v: 1,
        seq: 0,
        at: 0,
        body: LogBody::Notice { text: "hi".into() },
    };
    roundtrip_all(vec![
        ChatPush::Record { record },
        ChatPush::Live {
            event: LiveEvent::StepReset,
        },
        ChatPush::Reset {
            snapshot: ChatSnapshot {
                summary: sample_chat_summary(),
                records: Vec::new(),
                more_before: None,
                live_text: String::new(),
                live_reasoning: String::new(),
            },
        },
    ]);
}

#[test]
fn overview_enums_roundtrip() {
    roundtrip_all(vec![
        ProjectState::Closed,
        ProjectState::Starting {
            since: 0,
            detail: "starting".into(),
        },
        ProjectState::Ready,
        ProjectState::Failed {
            failure: StartFailure {
                kind: StartFailureKind::NoFlake,
                message: "no flake".into(),
                can_open_unjailed: true,
            },
        },
    ]);
    roundtrip_all(vec![
        StartFailureKind::NoFlake,
        StartFailureKind::RootRefused,
        StartFailureKind::JailUnavailable,
        StartFailureKind::BadConfig,
        StartFailureKind::WorkerCrashed,
        StartFailureKind::Timeout,
    ]);
    roundtrip_all(vec![
        ChatState::Idle,
        ChatState::Starting,
        ChatState::Thinking,
        ChatState::Responding,
        ChatState::Tool,
        ChatState::WaitingApproval,
        ChatState::WaitingQuestion,
        ChatState::WaitingAgents,
        ChatState::RateLimited { until: Some(1) },
        ChatState::Compacting,
        ChatState::Failed {
            message: "oops".into(),
        },
        ChatState::Interrupted,
    ]);
    roundtrip(sample_project_summary());
    roundtrip(sample_chat_summary());
    let overview = Overview {
        projects: vec![sample_project_summary()],
        chats: vec![sample_chat_summary()],
        attention: vec![sample_attention_item()],
        terminals: Vec::new(),
    };
    roundtrip(overview);
}

#[test]
fn protocol_enums_roundtrip() {
    roundtrip_all(vec![
        ClientFrame::Hello {
            protocol: PROTOCOL,
            build: "1.0".into(),
            env: BTreeMap::new(),
        },
        ClientFrame::Request {
            id: 1,
            req: ClientRequest::Status,
        },
    ]);
    roundtrip_all(vec![
        ServerFrame::Welcome {
            protocol: PROTOCOL,
            build: "1.0".into(),
            exe: PathBuf::from("/bin/gakode"),
            pid: 1,
        },
        ServerFrame::Mismatch {
            protocol: PROTOCOL,
            build: "1.0".into(),
            exe: PathBuf::from("/bin/gakode"),
        },
        ServerFrame::Response {
            id: 1,
            result: ClientResult::Ok {
                value: ClientResponse::Done,
            },
        },
        ServerFrame::Push {
            push: Push::Notice {
                level: NoticeLevel::Info,
                text: "hi".into(),
            },
        },
    ]);
    roundtrip_all(vec![
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
        ClientResult::Err {
            error: ServiceError::NotFound,
        },
    ]);
    let chat = ChatId::new();
    let project = ProjectId::from_root(std::path::Path::new("/tmp/demo"));
    let term = TermId::new();
    roundtrip_all(vec![
        ClientRequest::WatchOverview,
        ClientRequest::Status,
        ClientRequest::Reload,
        ClientRequest::Shutdown { force: true },
        ClientRequest::Catalog,
        ClientRequest::Focus {
            chat: Some(chat.clone()),
            active: true,
        },
        ClientRequest::ProjectOpen {
            root: PathBuf::from("/tmp/demo"),
            mode: OpenMode::Default,
        },
        ClientRequest::ProjectClose {
            project: project.clone(),
        },
        ClientRequest::ProjectRestart {
            project: project.clone(),
        },
        ClientRequest::ProjectForget {
            project: project.clone(),
        },
        ClientRequest::ProjectDiscover,
        ClientRequest::ProjectExec {
            project: project.clone(),
            argv: vec!["echo".into()],
            stdin: None,
        },
        ClientRequest::ProjectTool {
            project: project.clone(),
            tool: "read_file".into(),
            args: json!({}),
        },
        ClientRequest::ChatCreate {
            new: NewChat {
                project: project.clone(),
                agent: None,
                profile: None,
                title: None,
            },
        },
        ClientRequest::ChatWatch { chat: chat.clone() },
        ClientRequest::ChatUnwatch { chat: chat.clone() },
        ClientRequest::ChatHistory {
            chat: chat.clone(),
            before: 0,
        },
        ClientRequest::ChatSend {
            chat: chat.clone(),
            input: vec![Part::Text { text: "hi".into() }],
        },
        ClientRequest::ChatCancel { chat: chat.clone() },
        ClientRequest::ChatTakeQueued {
            chat: chat.clone(),
            id: 1,
        },
        ClientRequest::ChatUpdate {
            chat: chat.clone(),
            change: ChatChange::AutoEdit { on: true },
        },
        ClientRequest::ChatCompact { chat: chat.clone() },
        ClientRequest::ChatDelete { chat: chat.clone() },
        ClientRequest::Decide {
            id: AttentionId::new(),
            decision: Decision::Allow,
        },
        ClientRequest::TermOpen {
            open: TermOpen {
                project: None,
                cwd: PathBuf::from("/tmp"),
                kind: TermKind::Shell,
                title: None,
                cols: 80,
                rows: 24,
            },
        },
        ClientRequest::TermWatch {
            term: term.clone(),
            cols: 80,
            rows: 24,
        },
        ClientRequest::TermUnwatch { term: term.clone() },
        ClientRequest::TermInput {
            term: term.clone(),
            event: gakode_core::InputEvent::Focus { gained: true },
        },
        ClientRequest::TermResize {
            term: term.clone(),
            cols: 80,
            rows: 24,
        },
        ClientRequest::TermScrollback {
            term: term.clone(),
            from: 0,
            count: 10,
        },
        ClientRequest::TermRename {
            term: term.clone(),
            title: "shell".into(),
        },
        ClientRequest::TermClose { term },
    ]);
    roundtrip_all(vec![
        ClientResponse::Done,
        ClientResponse::Project {
            id: project.clone(),
        },
        ClientResponse::Paths {
            paths: vec![PathBuf::from("/tmp/demo")],
        },
        ClientResponse::Chat { id: chat },
        ClientResponse::Records {
            records: Vec::new(),
        },
        ClientResponse::Exec {
            output: sample_exec_output(),
        },
        ClientResponse::Tool {
            result: sample_tool_result(),
        },
        ClientResponse::Catalog {
            catalog: Catalog {
                agents: vec![AgentInfo {
                    name: "lead".into(),
                    mode: AgentMode::Primary,
                    description: "lead agent".into(),
                }],
                commands: Vec::new(),
                profiles: vec!["default".into()],
                default_agent: "lead".into(),
                default_profile: "default".into(),
            },
        },
        ClientResponse::Term { id: TermId::new() },
        ClientResponse::Rows {
            rows: vec![Row {
                y: 0,
                runs: Vec::new(),
            }],
        },
        ClientResponse::Decided {
            outcome: DecideOutcome::Applied,
        },
        ClientResponse::Parts {
            parts: vec![Part::Text { text: "hi".into() }],
        },
        ClientResponse::Status {
            build: "1.0".into(),
            running_turns: 0,
            terminals: 0,
            clients: 1,
        },
    ]);
    roundtrip_all(vec![
        NoticeLevel::Info,
        NoticeLevel::Warn,
        NoticeLevel::Error,
    ]);
    roundtrip_all(vec![
        Push::Overview {
            overview: Overview {
                projects: Vec::new(),
                chats: Vec::new(),
                attention: Vec::new(),
                terminals: Vec::new(),
            },
        },
        Push::Chat {
            chat: ChatId::new(),
            item: ChatPush::Live {
                event: LiveEvent::StepReset,
            },
        },
        Push::Term {
            term: TermId::new(),
            frame: sample_term_frame(),
        },
        Push::TermExited {
            term: TermId::new(),
            code: Some(0),
        },
        Push::Clipboard {
            text: "copied".into(),
        },
        Push::Bell {
            term: TermId::new(),
        },
        Push::Notice {
            level: NoticeLevel::Warn,
            text: "careful".into(),
        },
    ]);
}

#[test]
fn terminal_enums_roundtrip() {
    roundtrip_all(vec![
        TermKind::Shell,
        TermKind::Editor {
            path: Some(PathBuf::from("a.rs")),
            line: Some(10),
        },
        TermKind::Command {
            argv: vec!["bash".into()],
        },
    ]);
    roundtrip_all(vec![Color::Index(1), Color::Rgb(1, 2, 3)]);
    roundtrip_all(vec![
        CursorShape::Block,
        CursorShape::Beam,
        CursorShape::Underline,
    ]);
    roundtrip(sample_term_frame());
}

#[test]
fn color_is_untagged_in_json() {
    let index = serde_json::to_value(Color::Index(4)).unwrap();
    assert_eq!(index, Value::from(4));
    let rgb = serde_json::to_value(Color::Rgb(1, 2, 3)).unwrap();
    assert_eq!(rgb, json!([1, 2, 3]));
}
