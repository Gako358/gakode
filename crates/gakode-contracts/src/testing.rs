use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_core::Stream;
use gakode_core::config::{Config, ModelRef};
use gakode_core::{AttentionId, ChatId, InputEvent, ProjectId, TermId, TurnId};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::{
    AgentDef, Assets, Attention, ChatChange, ChatKind, ChatPush, ChatState, ChatStore, ChatSummary,
    Chats, DecideOutcome, Decision, LiveEvent, LogBody, LogRecord, ModelClient, ModelError,
    ModelEvent, ModelInfo, ModelRegistry, ModelRequest, NewChat, OpenMode, Part, ProjectState,
    ProjectSummary, Projects, Row, ServiceError, Settings, SettingsHandle, SpawnAgent,
    SubagentReport, TaskBoard, TermEffect, TermFrame, TermOpen, TermSummary, Terminals, ToolCall,
    ToolCtx, ToolGateway, ToolResult, ToolSpec, TurnEngine, TurnEvent, TurnInput, TurnOutcome,
    WorkerError, WorkerReady, WorkerRequest, WorkerResponse,
};

struct VecStream<T> {
    items: VecDeque<T>,
}

impl<T: Unpin> Stream for VecStream<T> {
    type Item = T;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.get_mut().items.pop_front())
    }
}

pub struct FakeModel {
    steps: Mutex<VecDeque<Vec<Result<ModelEvent, ModelError>>>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl FakeModel {
    pub fn new(steps: Vec<Vec<Result<ModelEvent, ModelError>>>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ModelClient for FakeModel {
    async fn stream(
        &self,
        req: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<crate::ModelStream, ModelError> {
        self.requests.lock().unwrap().push(req);
        let step = self.steps.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::pin(VecStream { items: step.into() }))
    }
}

pub struct FakeRegistry {
    info: ModelInfo,
    client: Arc<dyn ModelClient>,
}

impl FakeRegistry {
    pub fn new(info: ModelInfo, client: Arc<dyn ModelClient>) -> Arc<Self> {
        Arc::new(Self { info, client })
    }
}

#[async_trait]
impl ModelRegistry for FakeRegistry {
    async fn info(&self, _model: &ModelRef) -> Result<ModelInfo, ModelError> {
        Ok(self.info.clone())
    }

    async fn client(&self, _model: &ModelRef) -> Result<Arc<dyn ModelClient>, ModelError> {
        Ok(self.client.clone())
    }

    fn refresh(&self) {}
}

pub struct EngineStep {
    pub calls: Vec<ToolCall>,
    pub events: Vec<TurnEvent>,
    pub outcome: TurnOutcome,
}

pub struct FakeEngine {
    turns: Mutex<VecDeque<EngineStep>>,
    inputs: Mutex<Vec<TurnInput>>,
}

impl FakeEngine {
    pub fn new(turns: Vec<EngineStep>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            inputs: Mutex::new(Vec::new()),
        })
    }

    pub fn inputs(&self) -> Vec<TurnInput> {
        self.inputs.lock().unwrap().clone()
    }
}

#[async_trait]
impl TurnEngine for FakeEngine {
    async fn run_turn(
        &self,
        input: TurnInput,
        gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        let ctx = input.ctx.clone();
        self.inputs.lock().unwrap().push(input);
        let Some(step) = self.turns.lock().unwrap().pop_front() else {
            return TurnOutcome::Completed;
        };
        for call in step.calls {
            let _ = gateway.call(&ctx, call, cancel.clone()).await;
        }
        for event in step.events {
            if events.send(event).await.is_err() {
                break;
            }
        }
        step.outcome
    }

    async fn compact(
        &self,
        _input: TurnInput,
        _cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        Ok("summary".to_string())
    }
}

type GatewayFn = Box<dyn Fn(&ToolCall) -> ToolResult + Send + Sync>;

pub struct FakeGateway {
    tools: Vec<ToolSpec>,
    f: GatewayFn,
    calls: Mutex<Vec<ToolCall>>,
}

impl FakeGateway {
    pub fn new(
        tools: Vec<ToolSpec>,
        f: impl Fn(&ToolCall) -> ToolResult + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            tools,
            f: Box::new(f),
            calls: Mutex::new(Vec::new()),
        })
    }

    pub fn calls(&self) -> Vec<ToolCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl ToolGateway for FakeGateway {
    async fn call(&self, _ctx: &ToolCtx, call: ToolCall, _cancel: CancellationToken) -> ToolResult {
        let result = (self.f)(&call);
        self.calls.lock().unwrap().push(call);
        result
    }

    async fn tools(
        &self,
        _project: &ProjectId,
        _settings: &Settings,
        _agent: &AgentDef,
        _kind: ChatKind,
    ) -> Result<Arc<[ToolSpec]>, ServiceError> {
        Ok(self.tools.clone().into())
    }
}

type ProjectsFn = Box<dyn Fn(&WorkerRequest) -> Result<WorkerResponse, WorkerError> + Send + Sync>;

pub struct FakeProjects {
    ready: WorkerReady,
    f: ProjectsFn,
    requests: Mutex<Vec<WorkerRequest>>,
    projects: watch::Sender<Vec<ProjectSummary>>,
    closed: Mutex<Vec<ProjectId>>,
}

impl FakeProjects {
    pub fn new(
        ready: WorkerReady,
        f: impl Fn(&WorkerRequest) -> Result<WorkerResponse, WorkerError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        let (projects, _rx) = watch::channel(Vec::new());
        Arc::new(Self {
            ready,
            f: Box::new(f),
            requests: Mutex::new(Vec::new()),
            projects,
            closed: Mutex::new(Vec::new()),
        })
    }

    pub fn requests(&self) -> Vec<WorkerRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn set_projects(&self, projects: Vec<ProjectSummary>) {
        self.projects.send_replace(projects);
    }

    pub fn closed(&self) -> Vec<ProjectId> {
        self.closed.lock().unwrap().clone()
    }
}

#[async_trait]
impl Projects for FakeProjects {
    fn watch(&self) -> watch::Receiver<Vec<ProjectSummary>> {
        self.projects.subscribe()
    }

    async fn open(&self, root: PathBuf, _mode: OpenMode) -> Result<ProjectId, ServiceError> {
        Ok(ProjectId::from_root(&root))
    }

    async fn close(&self, id: &ProjectId) -> Result<(), ServiceError> {
        self.closed.lock().unwrap().push(id.clone());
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
        _progress: Option<mpsc::Sender<crate::ToolProgress>>,
        _cancel: CancellationToken,
    ) -> Result<WorkerResponse, WorkerError> {
        let result = (self.f)(&req);
        self.requests.lock().unwrap().push(req);
        result
    }

    async fn ready(&self, _id: &ProjectId) -> Result<WorkerReady, WorkerError> {
        Ok(self.ready.clone())
    }

    fn set_client_env(&self, _env: BTreeMap<String, String>) {}

    async fn shutdown(&self) {}
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChatsCall {
    Create(NewChat),
    Send { chat: ChatId, input: Vec<Part> },
    Cancel(ChatId),
    Stop(ChatId),
    TakeQueued { chat: ChatId, id: u64 },
    Update { chat: ChatId, change: ChatChange },
    Compact(ChatId),
    RequestCompaction { chat: ChatId, summary: String },
    Delete(ChatId),
    SetTasks { chat: ChatId, board: TaskBoard },
}

pub struct FakeChats {
    chats: watch::Sender<Vec<ChatSummary>>,
    auto_edit: Mutex<bool>,
    allow_all: Mutex<bool>,
    subagent: Mutex<Result<SubagentReport, ServiceError>>,
    calls: Mutex<Vec<ChatsCall>>,
    pushes: Mutex<BTreeMap<ChatId, broadcast::Sender<ChatPush>>>,
}

impl FakeChats {
    pub fn new() -> Arc<Self> {
        let (chats, _rx) = watch::channel(Vec::new());
        Arc::new(Self {
            chats,
            auto_edit: Mutex::new(false),
            allow_all: Mutex::new(false),
            subagent: Mutex::new(Err(ServiceError::NotFound)),
            calls: Mutex::new(Vec::new()),
            pushes: Mutex::new(BTreeMap::new()),
        })
    }

    pub fn calls(&self) -> Vec<ChatsCall> {
        self.calls.lock().unwrap().clone()
    }

    pub fn set_chats(&self, chats: Vec<ChatSummary>) {
        self.chats.send_replace(chats);
    }

    pub fn set_auto_edit(&self, on: bool) {
        *self.auto_edit.lock().unwrap() = on;
    }

    pub fn set_allow_all(&self, on: bool) {
        *self.allow_all.lock().unwrap() = on;
    }

    pub fn set_subagent(&self, report: Result<SubagentReport, ServiceError>) {
        *self.subagent.lock().unwrap() = report;
    }

    pub fn push(&self, chat: &ChatId, item: ChatPush) {
        let mut pushes = self.pushes.lock().unwrap();
        let tx = pushes
            .entry(chat.clone())
            .or_insert_with(|| broadcast::channel(1024).0);
        let _ = tx.send(item);
    }
}

#[async_trait]
impl Chats for FakeChats {
    fn watch(&self) -> watch::Receiver<Vec<ChatSummary>> {
        self.chats.subscribe()
    }

    async fn create(&self, new: NewChat) -> Result<ChatId, ServiceError> {
        self.calls.lock().unwrap().push(ChatsCall::Create(new));
        Ok(ChatId::new())
    }

    async fn send(&self, chat: &ChatId, input: Vec<Part>) -> Result<(), ServiceError> {
        self.calls.lock().unwrap().push(ChatsCall::Send {
            chat: chat.clone(),
            input,
        });
        Ok(())
    }

    async fn cancel(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.calls
            .lock()
            .unwrap()
            .push(ChatsCall::Cancel(chat.clone()));
        Ok(())
    }

    async fn stop(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.calls
            .lock()
            .unwrap()
            .push(ChatsCall::Stop(chat.clone()));
        Ok(())
    }

    async fn take_queued(&self, chat: &ChatId, id: u64) -> Result<Vec<Part>, ServiceError> {
        self.calls.lock().unwrap().push(ChatsCall::TakeQueued {
            chat: chat.clone(),
            id,
        });
        Ok(vec![Part::Text {
            text: "queued".into(),
        }])
    }

    async fn update(&self, chat: &ChatId, change: ChatChange) -> Result<(), ServiceError> {
        self.calls.lock().unwrap().push(ChatsCall::Update {
            chat: chat.clone(),
            change,
        });
        Ok(())
    }

    async fn compact(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.calls
            .lock()
            .unwrap()
            .push(ChatsCall::Compact(chat.clone()));
        Ok(())
    }

    async fn request_compaction(&self, chat: &ChatId, summary: String) -> Result<(), ServiceError> {
        self.calls
            .lock()
            .unwrap()
            .push(ChatsCall::RequestCompaction {
                chat: chat.clone(),
                summary,
            });
        Ok(())
    }

    async fn delete(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.calls
            .lock()
            .unwrap()
            .push(ChatsCall::Delete(chat.clone()));
        Ok(())
    }

    async fn subscribe(
        &self,
        chat: &ChatId,
        _limit: usize,
    ) -> Result<(crate::ChatSnapshot, broadcast::Receiver<ChatPush>), ServiceError> {
        let rx = {
            let mut pushes = self.pushes.lock().unwrap();
            let tx = pushes
                .entry(chat.clone())
                .or_insert_with(|| broadcast::channel(1024).0);
            tx.subscribe()
        };
        let summary = self
            .chats
            .borrow()
            .iter()
            .find(|c| &c.id == chat)
            .cloned()
            .unwrap_or_else(|| chat_summary(chat.as_str(), ChatState::Idle));
        let snapshot = crate::ChatSnapshot {
            summary,
            records: Vec::new(),
            more_before: None,
            live_text: String::new(),
            live_reasoning: String::new(),
        };
        Ok((snapshot, rx))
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
        self.subagent.lock().unwrap().clone()
    }

    async fn set_tasks(&self, chat: &ChatId, board: TaskBoard) -> Result<(), ServiceError> {
        self.calls.lock().unwrap().push(ChatsCall::SetTasks {
            chat: chat.clone(),
            board,
        });
        Ok(())
    }

    async fn tasks(&self, _chat: &ChatId) -> Result<TaskBoard, ServiceError> {
        Ok(TaskBoard::default())
    }

    fn auto_edit(&self, _root_chat: &ChatId) -> bool {
        *self.auto_edit.lock().unwrap()
    }

    fn allow_all(&self, _root_chat: &ChatId) -> bool {
        *self.allow_all.lock().unwrap()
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

    fn publish(&self, chat: &ChatId, event: LiveEvent) {
        self.push(chat, ChatPush::Live { event });
    }

    async fn shutdown(&self) {}
}

pub struct FakeAttention {
    items: watch::Sender<Vec<crate::AttentionItem>>,
    decisions: Mutex<Vec<(AttentionId, Decision)>>,
}

impl FakeAttention {
    pub fn new() -> Arc<Self> {
        let (items, _rx) = watch::channel(Vec::new());
        Arc::new(Self {
            items,
            decisions: Mutex::new(Vec::new()),
        })
    }

    pub fn set(&self, items: Vec<crate::AttentionItem>) {
        self.items.send_replace(items);
    }

    pub fn decisions(&self) -> Vec<(AttentionId, Decision)> {
        self.decisions.lock().unwrap().clone()
    }
}

#[async_trait]
impl Attention for FakeAttention {
    fn watch(&self) -> watch::Receiver<Vec<crate::AttentionItem>> {
        self.items.subscribe()
    }

    async fn decide(&self, id: &AttentionId, d: Decision) -> DecideOutcome {
        self.decisions.lock().unwrap().push((id.clone(), d));
        DecideOutcome::Applied
    }

    fn reevaluate(&self, _root_chat: &ChatId) {}
}

pub struct FakeTerminals {
    list: watch::Sender<Vec<TermSummary>>,
    frame: Mutex<TermFrame>,
    revision: watch::Sender<u64>,
    inputs: Mutex<Vec<InputEvent>>,
    effects: broadcast::Sender<TermEffect>,
    closed: Mutex<Vec<TermId>>,
}

impl FakeTerminals {
    pub fn new() -> Arc<Self> {
        let (list, _rx) = watch::channel(Vec::new());
        let (revision, _rx2) = watch::channel(0);
        let (effects, _rx3) = broadcast::channel(256);
        let frame = TermFrame {
            rev: 0,
            full: true,
            cols: 80,
            rows: 24,
            changed: Vec::new(),
            cursor: None,
            mouse: false,
            title: String::new(),
            scrollback: 0,
        };
        Arc::new(Self {
            list,
            frame: Mutex::new(frame),
            revision,
            inputs: Mutex::new(Vec::new()),
            effects,
            closed: Mutex::new(Vec::new()),
        })
    }

    pub fn set_frame(&self, frame: TermFrame) {
        self.revision.send_replace(frame.rev);
        *self.frame.lock().unwrap() = frame;
    }

    pub fn inputs(&self) -> Vec<InputEvent> {
        self.inputs.lock().unwrap().clone()
    }

    pub fn set_list(&self, terminals: Vec<TermSummary>) {
        self.list.send_replace(terminals);
    }

    pub fn closed(&self) -> Vec<TermId> {
        self.closed.lock().unwrap().clone()
    }
}

#[async_trait]
impl Terminals for FakeTerminals {
    fn watch_list(&self) -> watch::Receiver<Vec<TermSummary>> {
        self.list.subscribe()
    }

    async fn open(
        &self,
        _open: TermOpen,
        _env: BTreeMap<String, String>,
    ) -> Result<TermId, ServiceError> {
        Ok(TermId::new())
    }

    fn revision(&self, _id: &TermId) -> Result<watch::Receiver<u64>, ServiceError> {
        Ok(self.revision.subscribe())
    }

    fn frame(&self, _id: &TermId, _since: Option<u64>) -> Result<TermFrame, ServiceError> {
        Ok(self.frame.lock().unwrap().clone())
    }

    fn scrollback(&self, _id: &TermId, _from: u32, _count: u16) -> Result<Vec<Row>, ServiceError> {
        Ok(Vec::new())
    }

    async fn input(&self, _id: &TermId, event: InputEvent) -> Result<(), ServiceError> {
        self.inputs.lock().unwrap().push(event);
        Ok(())
    }

    fn resize(&self, _id: &TermId, _cols: u16, _rows: u16) -> Result<(), ServiceError> {
        Ok(())
    }

    fn rename(&self, _id: &TermId, _title: String) -> Result<(), ServiceError> {
        Ok(())
    }

    async fn close(&self, id: &TermId) -> Result<(), ServiceError> {
        self.closed.lock().unwrap().push(id.clone());
        Ok(())
    }

    fn side_effects(&self) -> broadcast::Receiver<TermEffect> {
        self.effects.subscribe()
    }

    async fn shutdown(&self) {}
}

pub struct MemoryStore {
    logs: Mutex<BTreeMap<ChatId, Vec<LogRecord>>>,
    blobs: Mutex<BTreeMap<ChatId, BTreeMap<String, Vec<u8>>>>,
    seq: Mutex<BTreeMap<ChatId, u64>>,
}

impl MemoryStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            logs: Mutex::new(BTreeMap::new()),
            blobs: Mutex::new(BTreeMap::new()),
            seq: Mutex::new(BTreeMap::new()),
        })
    }

    fn append_record(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        let seq = {
            let mut seq_map = self.seq.lock().unwrap();
            let entry = seq_map.entry(chat.clone()).or_insert(0);
            let seq = *entry;
            *entry += 1;
            seq
        };
        let record = LogRecord {
            v: 1,
            seq,
            at: now_ms(),
            body,
        };
        self.logs
            .lock()
            .unwrap()
            .entry(chat.clone())
            .or_default()
            .push(record.clone());
        Ok(record)
    }
}

impl ChatStore for MemoryStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.append_record(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.append_record(chat, body)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        Ok(self
            .logs
            .lock()
            .unwrap()
            .get(chat)
            .cloned()
            .unwrap_or_default())
    }

    fn list(&self) -> io::Result<Vec<ChatId>> {
        Ok(self.logs.lock().unwrap().keys().cloned().collect())
    }

    fn delete(&self, chat: &ChatId) -> io::Result<()> {
        self.logs.lock().unwrap().remove(chat);
        self.blobs.lock().unwrap().remove(chat);
        self.seq.lock().unwrap().remove(chat);
        Ok(())
    }

    fn put_blob(&self, chat: &ChatId, data: &[u8]) -> io::Result<String> {
        let sha = gakode_core::sha256_hex(data);
        self.blobs
            .lock()
            .unwrap()
            .entry(chat.clone())
            .or_default()
            .insert(sha.clone(), data.to_vec());
        Ok(sha)
    }

    fn get_blob(&self, chat: &ChatId, sha: &str) -> io::Result<Vec<u8>> {
        self.blobs
            .lock()
            .unwrap()
            .get(chat)
            .and_then(|m| m.get(sha).cloned())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "blob not found"))
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn default_config_json() -> Value {
    serde_json::json!({
        "schemaVersion": 1,
        "defaultAgent": "lead",
        "defaultProfile": "default",
        "agentsFile": "/nix/store/placeholder/AGENTS.md",
        "agentsFileJailed": "/nix/store/placeholder/AGENTS-jail.md",
        "agentsFileUnjailed": "/nix/store/placeholder/AGENTS-unjailed.md",
        "agentsDirs": [],
        "skillsDirs": [],
        "commandsDirs": [],
        "reviewStandardsFile": null,
        "worker": null,
        "jail": { "enable": false, "launcher": "/nix/store/placeholder/bin/gakode-jail" },
        "providers": {
            "default": { "kind": "anthropic", "baseUrl": "https://api.anthropic.com", "apiKeyFile": null }
        },
        "models": {},
        "profiles": {
            "default": { "default": { "model": "default/test-model" }, "agents": {}, "extraModels": [] }
        },
        "approval": { "byDefault": "ask", "deny": {}, "ask": {}, "allow": {} },
        "hooks": {},
        "mcp": {},
        "projects": { "discover": [], "settings": {} },
        "notifications": { "approval": true, "question": true, "finished": true, "failed": true, "minTurnSeconds": 20 },
        "keys": { "terminalLeader": "C-SPC" },
        "limits": { "maxParallelAgents": 64, "toolOutputBytes": 50000 }
    })
}

fn merge_json(base: &mut Value, patch: Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                merge_json(base_map.entry(key).or_insert(Value::Null), value);
            }
        }
        (slot, value) => {
            *slot = value;
        }
    }
}

pub fn test_settings(config: Value, agents: Vec<AgentDef>) -> Arc<SettingsHandle> {
    let mut merged = default_config_json();
    merge_json(&mut merged, config);
    let config: Config = serde_json::from_value(merged).expect("test config must deserialize");
    let assets = Assets {
        agents: agents.into_iter().map(|a| (a.name.clone(), a)).collect(),
        skills: BTreeMap::new(),
        commands: BTreeMap::new(),
    };
    let settings = Settings { config, assets };
    SettingsHandle::new(Box::new(move || Ok(settings.clone()))).expect("test settings must load")
}

pub fn test_ctx(settings: Arc<Settings>, agent: &str) -> ToolCtx {
    let chat = ChatId::new();
    ToolCtx {
        project: ProjectId::from_root(Path::new("/tmp/gakode-test")),
        root: PathBuf::from("/tmp/gakode-test"),
        chat: chat.clone(),
        root_chat: chat,
        turn: TurnId::new(),
        kind: ChatKind::Primary,
        agent: agent.to_string(),
        profile: settings.config.default_profile.clone(),
        follow_up_active: false,
        settings,
    }
}

pub fn chat_summary(id: &str, state: ChatState) -> ChatSummary {
    ChatSummary {
        id: ChatId::from(id),
        project: ProjectId::from_root(Path::new("/tmp/gakode-test")),
        parent: None,
        agent: "lead".to_string(),
        profile: "default".to_string(),
        model: ModelRef {
            provider: "default".to_string(),
            model: "test-model".to_string(),
        },
        variant: None,
        title: String::new(),
        state,
        step: None,
        tasks_done: 0,
        tasks_total: 0,
        usage: crate::Usage::default(),
        context_percent: None,
        context_tokens: None,
        context_limit: None,
        cost_usd: None,
        cost_estimated: false,
        auto_edit: false,
        allow_all: false,
        queued: 0,
        turn_started: None,
        worked_ms: 0,
        last_worked_ms: None,
        updated: 0,
    }
}

pub fn project_summary(name: &str, state: ProjectState) -> ProjectSummary {
    ProjectSummary {
        id: ProjectId::from_root(Path::new(name)),
        root: PathBuf::from(name),
        name: name.to_string(),
        state,
        jailed: true,
        profile: "default".to_string(),
        mcp: Vec::new(),
        warnings: Vec::new(),
        last_used: 0,
    }
}
