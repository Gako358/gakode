#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gakode_chats::ChatDeps;
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::{ChatId, ProjectId};
use serde_json::json;
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;

pub fn lead_agent() -> AgentDef {
    AgentDef {
        name: "lead".into(),
        mode: AgentMode::Primary,
        description: "lead agent".into(),
        disabled_tools: Vec::new(),
        spawnable_by: Vec::new(),
        prompt: "You are the lead.".into(),
    }
}

pub fn helper_agent() -> AgentDef {
    AgentDef {
        name: "helper".into(),
        mode: AgentMode::Subagent,
        description: "helper agent".into(),
        disabled_tools: Vec::new(),
        spawnable_by: vec!["lead".into()],
        prompt: "You help the lead.".into(),
    }
}

pub fn test_config(profile: &str, provider: &str, model: &str) -> serde_json::Value {
    json!({
        "defaultAgent": "lead",
        "defaultProfile": profile,
        // system_prompt() reads these from disk; the placeholder default config template
        // points at /nix/store paths that do not exist.
        "agentsFile": "/dev/null",
        "agentsFileJailed": "/dev/null",
        "agentsFileUnjailed": "/dev/null",
        "providers": { provider: { "kind": "anthropic", "baseUrl": "https://example.invalid", "apiKeyFile": null } },
        "profiles": { profile: { "default": { "model": format!("{provider}/{model}"), "variant": null }, "agents": {}, "extraModels": [] } },
    })
}

pub fn settings_for(
    profile: &str,
    provider: &str,
    model: &str,
    agents: Vec<AgentDef>,
) -> Arc<SettingsHandle> {
    test_settings(test_config(profile, provider, model), agents)
}

/// `test_settings` has no way to inject commands, so this clones its output and swaps in the
/// commands a test needs.
pub fn settings_with_commands(
    profile: &str,
    provider: &str,
    model: &str,
    agents: Vec<AgentDef>,
    commands: Vec<CommandDef>,
) -> Arc<SettingsHandle> {
    let base = settings_for(profile, provider, model, agents);
    let mut settings = (*base.current()).clone();
    settings.assets.commands = commands.into_iter().map(|c| (c.name.clone(), c)).collect();
    SettingsHandle::new(Box::new(move || Ok(settings.clone()))).expect("settings must load")
}

pub fn model_info(provider: &str, model: &str, engine: EngineKind) -> ModelInfo {
    ModelInfo {
        model: gakode_core::config::ModelRef {
            provider: provider.into(),
            model: model.into(),
        },
        engine,
        context_tokens: Some(100_000),
        max_output_tokens: 4_096,
        price: None,
        images: false,
    }
}

pub fn empty_hook_outcome() -> HookOutcome {
    HookOutcome {
        approval: None,
        reject: None,
        follow_up: None,
        system_messages: Vec::new(),
        additional_context: Vec::new(),
        notices: Vec::new(),
    }
}

/// The handles a test needs to poke the fakes after they have been handed to `ChatDeps`.
pub struct Fakes {
    pub projects: Arc<FakeProjects>,
    pub attention: Arc<FakeAttention>,
}

pub fn make_deps_with_fakes(
    settings: Arc<SettingsHandle>,
    project: &ProjectSummary,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
) -> (ChatDeps, Fakes) {
    let fake_projects = FakeProjects::new(
        WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: Vec::new(),
            agents_md: Vec::new(),
        },
        |_req| {
            Ok(WorkerResponse::Hooks {
                outcome: empty_hook_outcome(),
            })
        },
    );
    fake_projects.set_projects(vec![project.clone()]);
    let gateway = FakeGateway::new(Vec::new(), |_call| ToolResult::text(""));
    let attention = FakeAttention::new();
    let info = model_info("fake", "model-a", EngineKind::Native);
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let native = FakeEngine::new(native_turns) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(claude_turns) as Arc<dyn TurnEngine>;
    let deps = ChatDeps {
        settings,
        store: MemoryStore::new(),
        projects: fake_projects.clone(),
        gateway,
        attention: attention.clone(),
        engines: Engines { native, claude },
        models,
    };
    (
        deps,
        Fakes {
            projects: fake_projects,
            attention,
        },
    )
}

/// A `Projects` double whose `ready()` can fail or hang, for testing the project-start wait
/// that the ready-made `FakeProjects` (always immediately `Ok`) cannot exercise.
pub enum ReadyMode {
    Immediate(WorkerReady),
    Fail(WorkerError),
    Forever,
}

pub struct ScriptedProjects {
    projects: tokio::sync::watch::Sender<Vec<ProjectSummary>>,
    ready_mode: Mutex<ReadyMode>,
}

impl ScriptedProjects {
    pub fn new(project: &ProjectSummary, ready_mode: ReadyMode) -> Arc<Self> {
        let (tx, _rx) = tokio::sync::watch::channel(vec![project.clone()]);
        Arc::new(Self {
            projects: tx,
            ready_mode: Mutex::new(ready_mode),
        })
    }

    pub fn set_ready_mode(&self, mode: ReadyMode) {
        *self.ready_mode.lock().unwrap() = mode;
    }

    /// Simulates the project being forgotten: `watch()` no longer lists it. `send_replace` (not
    /// `send`) is required here: `watch()` callers typically subscribe only transiently, so
    /// there is often no live receiver, and plain `send` silently drops the update then.
    pub fn forget_project(&self) {
        let _ = self.projects.send_replace(Vec::new());
    }
}

#[async_trait::async_trait]
impl Projects for ScriptedProjects {
    fn watch(&self) -> tokio::sync::watch::Receiver<Vec<ProjectSummary>> {
        self.projects.subscribe()
    }

    async fn open(
        &self,
        root: std::path::PathBuf,
        _mode: OpenMode,
    ) -> Result<ProjectId, ServiceError> {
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

    async fn discover(&self) -> Result<Vec<std::path::PathBuf>, ServiceError> {
        Ok(Vec::new())
    }

    async fn worker(
        &self,
        _id: &ProjectId,
        _req: WorkerRequest,
        _progress: Option<tokio::sync::mpsc::Sender<ToolProgress>>,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<WorkerResponse, WorkerError> {
        Ok(WorkerResponse::Hooks {
            outcome: empty_hook_outcome(),
        })
    }

    async fn ready(&self, _id: &ProjectId) -> Result<WorkerReady, WorkerError> {
        let outcome = {
            let mode = self.ready_mode.lock().unwrap();
            match &*mode {
                ReadyMode::Immediate(r) => Some(Ok(r.clone())),
                ReadyMode::Fail(e) => Some(Err(e.clone())),
                ReadyMode::Forever => None,
            }
        };
        match outcome {
            Some(r) => r,
            None => std::future::pending().await,
        }
    }

    fn set_client_env(&self, _env: std::collections::BTreeMap<String, String>) {}

    async fn shutdown(&self) {}
}

pub fn make_deps_with_projects(
    settings: Arc<SettingsHandle>,
    projects: Arc<dyn Projects>,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
) -> ChatDeps {
    make_deps_with_projects_and_store(
        settings,
        projects,
        MemoryStore::new(),
        native_turns,
        claude_turns,
    )
}

pub fn make_deps_with_projects_and_store(
    settings: Arc<SettingsHandle>,
    projects: Arc<dyn Projects>,
    store: Arc<dyn ChatStore>,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
) -> ChatDeps {
    let gateway = FakeGateway::new(Vec::new(), |_call| ToolResult::text(""));
    let attention = FakeAttention::new();
    let info = model_info("fake", "model-a", EngineKind::Native);
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let native = FakeEngine::new(native_turns) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(claude_turns) as Arc<dyn TurnEngine>;
    ChatDeps {
        settings,
        store,
        projects,
        gateway,
        attention,
        engines: Engines { native, claude },
        models,
    }
}

pub fn make_project(name: &str) -> ProjectSummary {
    project_summary(name, ProjectState::Ready)
}

pub fn make_deps(
    settings: Arc<SettingsHandle>,
    project: &ProjectSummary,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
) -> ChatDeps {
    make_deps_with_store(
        settings,
        project,
        native_turns,
        claude_turns,
        MemoryStore::new(),
    )
}

pub fn make_deps_with_store(
    settings: Arc<SettingsHandle>,
    project: &ProjectSummary,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
    store: Arc<dyn ChatStore>,
) -> ChatDeps {
    make_deps_full(
        settings,
        project,
        native_turns,
        claude_turns,
        store,
        |_req| {
            Ok(WorkerResponse::Hooks {
                outcome: empty_hook_outcome(),
            })
        },
    )
}

pub fn make_deps_with_hook(
    settings: Arc<SettingsHandle>,
    project: &ProjectSummary,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
    hook: impl Fn(&WorkerRequest) -> Result<WorkerResponse, WorkerError> + Send + Sync + 'static,
) -> ChatDeps {
    make_deps_full(
        settings,
        project,
        native_turns,
        claude_turns,
        MemoryStore::new(),
        hook,
    )
}

pub fn make_deps_full(
    settings: Arc<SettingsHandle>,
    project: &ProjectSummary,
    native_turns: Vec<EngineStep>,
    claude_turns: Vec<EngineStep>,
    store: Arc<dyn ChatStore>,
    hook: impl Fn(&WorkerRequest) -> Result<WorkerResponse, WorkerError> + Send + Sync + 'static,
) -> ChatDeps {
    let fake_projects = FakeProjects::new(
        WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: Vec::new(),
            agents_md: Vec::new(),
        },
        hook,
    );
    fake_projects.set_projects(vec![project.clone()]);
    let gateway = FakeGateway::new(Vec::new(), |_call| ToolResult::text(""));
    let attention = FakeAttention::new();
    let info = model_info("fake", "model-a", EngineKind::Native);
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let native = FakeEngine::new(native_turns) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(claude_turns) as Arc<dyn TurnEngine>;
    ChatDeps {
        settings,
        store,
        projects: fake_projects,
        gateway,
        attention,
        engines: Engines { native, claude },
        models,
    }
}

pub fn committed_assistant(text: &str) -> TurnEvent {
    TurnEvent::Committed {
        message: Message {
            role: Role::Assistant,
            parts: vec![Part::Text { text: text.into() }],
        },
    }
}

pub fn completed_step(text: &str) -> EngineStep {
    EngineStep {
        calls: Vec::new(),
        events: vec![committed_assistant(text)],
        outcome: TurnOutcome::Completed,
    }
}

/// A `TurnEngine` whose `run_turn` pauses right after starting, until `resume` is notified,
/// then sends whatever `set_committed` last set. Lets a test hold a turn open (so a later send
/// genuinely queues, or a sub-agent genuinely stays "running") without a sleep.
#[derive(Default)]
pub struct PausingEngine {
    pub calls: std::sync::atomic::AtomicUsize,
    pub entered: Notify,
    pub resume: Notify,
    committed: Mutex<Vec<TurnEvent>>,
}

impl PausingEngine {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set_committed(&self, events: Vec<TurnEvent>) {
        *self.committed.lock().unwrap() = events;
    }
}

#[async_trait::async_trait]
impl TurnEngine for PausingEngine {
    async fn run_turn(
        &self,
        _input: TurnInput,
        _gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.entered.notify_one();
        tokio::select! {
            _ = self.resume.notified() => {}
            _ = cancel.cancelled() => return TurnOutcome::Cancelled,
        }
        let committed = self.committed.lock().unwrap().drain(..).collect::<Vec<_>>();
        for event in committed {
            let _ = events.send(event).await;
        }
        TurnOutcome::Completed
    }

    async fn compact(
        &self,
        _input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        self.entered.notify_one();
        tokio::select! {
            _ = self.resume.notified() => Ok("summary".into()),
            _ = cancel.cancelled() => Err(ModelError {
                kind: ModelErrorKind::Cancelled,
                status: None,
                message: "cancelled".into(),
            }),
        }
    }
}

pub async fn wait_for_turn_finished(rx: &mut tokio::sync::broadcast::Receiver<ChatPush>) {
    loop {
        match rx.recv().await {
            Ok(ChatPush::Record { record }) => {
                if matches!(record.body, LogBody::TurnFinished { .. }) {
                    return;
                }
            }
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

/// What a scripted `EndChat` should answer with, for L tests: a confirmed `Done`, a reply the
/// production code cannot treat as a confirmation even though the call itself succeeded, or an
/// outright failure.
#[derive(Clone, Copy)]
pub enum EndChatOutcome {
    Done,
    Ambiguous,
    Failed,
}

#[derive(Clone, Copy)]
struct Activity {
    generation: u64,
    epoch: u64,
    live: bool,
}

/// One recorded `stop_if_idle` call: the project, the ticket it was called with, and whether
/// it was the claim that won.
pub type Claim = (ProjectId, (u64, u64), bool);

/// A `Projects` double that tracks one `idle_ticket`/`stop_if_idle` generation+epoch per
/// project, coalescing repeated or stale claims the same way the real implementation is
/// contracted to (`stop_if_idle` claims a given (project, generation, epoch) at most once), so
/// tests can assert on `successful_claims()`/`claims()` directly instead of relying on sleeps.
pub struct LifecycleProjects {
    projects: watch::Sender<Vec<ProjectSummary>>,
    activity: Mutex<HashMap<ProjectId, Activity>>,
    stopped: Mutex<HashSet<(ProjectId, u64, u64)>>,
    requests: Mutex<Vec<WorkerRequest>>,
    end_chat_outcomes: Mutex<HashMap<ChatId, EndChatOutcome>>,
    claims: Mutex<Vec<Claim>>,
    gate_chat: Mutex<Option<ChatId>>,
    gate_entered: Notify,
    gate_release: Notify,
}

impl LifecycleProjects {
    pub fn new(projects: Vec<ProjectSummary>) -> Arc<Self> {
        let activity = projects
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    Activity {
                        generation: 1,
                        epoch: 1,
                        live: true,
                    },
                )
            })
            .collect();
        let (tx, _rx) = watch::channel(projects);
        Arc::new(Self {
            projects: tx,
            activity: Mutex::new(activity),
            stopped: Mutex::new(HashSet::new()),
            requests: Mutex::new(Vec::new()),
            end_chat_outcomes: Mutex::new(HashMap::new()),
            claims: Mutex::new(Vec::new()),
            gate_chat: Mutex::new(None),
            gate_entered: Notify::new(),
            gate_release: Notify::new(),
        })
    }

    pub fn requests(&self) -> Vec<WorkerRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn end_chat_ids(&self) -> Vec<ChatId> {
        self.requests()
            .into_iter()
            .filter_map(|r| match r {
                WorkerRequest::EndChat { chat } => Some(chat),
                _ => None,
            })
            .collect()
    }

    pub fn set_end_chat_outcome(&self, chat: ChatId, outcome: EndChatOutcome) {
        self.end_chat_outcomes.lock().unwrap().insert(chat, outcome);
    }

    /// Simulates a non-cleanup worker admission (a new/resumed chat, a restart, ...) bumping
    /// this project's activity epoch: a ticket captured before this call becomes stale.
    pub fn bump_epoch(&self, project: &ProjectId) {
        if let Some(a) = self.activity.lock().unwrap().get_mut(project) {
            a.epoch += 1;
        }
    }

    pub fn set_live(&self, project: &ProjectId, live: bool) {
        if let Some(a) = self.activity.lock().unwrap().get_mut(project) {
            a.live = live;
        }
    }

    pub fn claims(&self) -> Vec<Claim> {
        self.claims.lock().unwrap().clone()
    }

    pub fn successful_claims(&self) -> usize {
        self.claims
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, claimed)| *claimed)
            .count()
    }

    /// Makes `worker()` pause right before answering an `EndChat` for `chat`, until
    /// `release_gate()` is called, so a test can inject work between this chat's cleanup and
    /// `delete()`'s final survivor recheck without a sleep.
    pub fn gate_end_chat(&self, chat: ChatId) {
        *self.gate_chat.lock().unwrap() = Some(chat);
    }

    pub async fn wait_for_gate(&self) {
        self.gate_entered.notified().await;
    }

    pub fn release_gate(&self) {
        self.gate_release.notify_one();
    }
}

#[async_trait::async_trait]
impl Projects for LifecycleProjects {
    fn watch(&self) -> watch::Receiver<Vec<ProjectSummary>> {
        self.projects.subscribe()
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
        _progress: Option<mpsc::Sender<ToolProgress>>,
        _cancel: CancellationToken,
    ) -> Result<WorkerResponse, WorkerError> {
        self.requests.lock().unwrap().push(req.clone());
        let WorkerRequest::EndChat { chat } = &req else {
            return Ok(WorkerResponse::Done);
        };
        let gated = *self.gate_chat.lock().unwrap() == Some(chat.clone());
        if gated {
            self.gate_entered.notify_one();
            self.gate_release.notified().await;
        }
        match self.end_chat_outcomes.lock().unwrap().get(chat) {
            Some(EndChatOutcome::Done) | None => Ok(WorkerResponse::Done),
            Some(EndChatOutcome::Ambiguous) => Ok(WorkerResponse::Tool {
                result: ToolResult::text(""),
            }),
            Some(EndChatOutcome::Failed) => Err(WorkerError::Crashed {
                message: "end chat failed".into(),
            }),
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

    fn idle_ticket(&self, id: &ProjectId) -> Option<(u64, u64)> {
        let activity = self.activity.lock().unwrap();
        activity
            .get(id)
            .and_then(|a| a.live.then_some((a.generation, a.epoch)))
    }

    fn stop_if_idle(&self, id: &ProjectId, ticket: (u64, u64)) -> bool {
        let matches_live = {
            let activity = self.activity.lock().unwrap();
            activity
                .get(id)
                .is_some_and(|a| a.live && (a.generation, a.epoch) == ticket)
        };
        let claimed = matches_live
            && self
                .stopped
                .lock()
                .unwrap()
                .insert((id.clone(), ticket.0, ticket.1));
        self.claims
            .lock()
            .unwrap()
            .push((id.clone(), ticket, claimed));
        claimed
    }
}

/// A `ChatStore` double that delegates everything to `inner`, except that `delete()` fails
/// (without touching the inner store) for chat IDs listed in `failing`, simulating a
/// persistence failure during cleanup.
pub struct FailingDeleteStore {
    inner: Arc<dyn ChatStore>,
    failing: Mutex<HashSet<ChatId>>,
}

impl FailingDeleteStore {
    pub fn new(inner: Arc<dyn ChatStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            failing: Mutex::new(HashSet::new()),
        })
    }

    pub fn fail_delete(&self, chat: ChatId) {
        self.failing.lock().unwrap().insert(chat);
    }
}

impl ChatStore for FailingDeleteStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> std::io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> std::io::Result<LogRecord> {
        self.inner.append(chat, body)
    }

    fn read(&self, chat: &ChatId) -> std::io::Result<Vec<LogRecord>> {
        self.inner.read(chat)
    }

    fn list(&self) -> std::io::Result<Vec<ChatId>> {
        self.inner.list()
    }

    fn delete(&self, chat: &ChatId) -> std::io::Result<()> {
        if self.failing.lock().unwrap().contains(chat) {
            return Err(std::io::Error::other("simulated persistence failure"));
        }
        self.inner.delete(chat)
    }

    fn put_blob(&self, chat: &ChatId, data: &[u8]) -> std::io::Result<String> {
        self.inner.put_blob(chat, data)
    }

    fn get_blob(&self, chat: &ChatId, sha: &str) -> std::io::Result<Vec<u8>> {
        self.inner.get_blob(chat, sha)
    }
}

type Hook = Box<dyn FnOnce() + Send>;

/// A `ChatStore` double that runs one-shot hooks inside its next `read()` or `append()`, so a
/// test can place work at an exact point of the calling service without sleeping.
pub struct HookedStore {
    inner: Arc<dyn ChatStore>,
    around_read: Mutex<Option<(Hook, Hook)>>,
    before_append: Mutex<Option<Hook>>,
}

impl HookedStore {
    pub fn new(inner: Arc<dyn ChatStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            around_read: Mutex::new(None),
            before_append: Mutex::new(None),
        })
    }

    pub fn hook_next_read(
        &self,
        before: impl FnOnce() + Send + 'static,
        after: impl FnOnce() + Send + 'static,
    ) {
        *self.around_read.lock().unwrap() = Some((Box::new(before), Box::new(after)));
    }

    pub fn hook_next_append(&self, before: impl FnOnce() + Send + 'static) {
        *self.before_append.lock().unwrap() = Some(Box::new(before));
    }
}

impl ChatStore for HookedStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> std::io::Result<LogRecord> {
        self.inner.create(chat, body)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> std::io::Result<LogRecord> {
        let hook = self.before_append.lock().unwrap().take();
        if let Some(before) = hook {
            before();
        }
        self.inner.append(chat, body)
    }

    fn read(&self, chat: &ChatId) -> std::io::Result<Vec<LogRecord>> {
        let hooks = self.around_read.lock().unwrap().take();
        let Some((before, after)) = hooks else {
            return self.inner.read(chat);
        };
        before();
        let records = self.inner.read(chat);
        after();
        records
    }

    fn list(&self) -> std::io::Result<Vec<ChatId>> {
        self.inner.list()
    }

    fn delete(&self, chat: &ChatId) -> std::io::Result<()> {
        self.inner.delete(chat)
    }

    fn put_blob(&self, chat: &ChatId, data: &[u8]) -> std::io::Result<String> {
        self.inner.put_blob(chat, data)
    }

    fn get_blob(&self, chat: &ChatId, sha: &str) -> std::io::Result<Vec<u8>> {
        self.inner.get_blob(chat, sha)
    }
}
