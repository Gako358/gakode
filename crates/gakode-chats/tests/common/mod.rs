#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use gakode_chats::ChatDeps;
use gakode_contracts::testing::*;
use gakode_contracts::*;
use gakode_core::ProjectId;
use serde_json::json;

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
    let gateway = FakeGateway::new(Vec::new(), |_call| ToolResult::text(""));
    let attention = FakeAttention::new();
    let info = model_info("fake", "model-a", EngineKind::Native);
    let client = FakeModel::new(Vec::new()) as Arc<dyn ModelClient>;
    let models = FakeRegistry::new(info, client);
    let native = FakeEngine::new(native_turns) as Arc<dyn TurnEngine>;
    let claude = FakeEngine::new(claude_turns) as Arc<dyn TurnEngine>;
    ChatDeps {
        settings,
        store: MemoryStore::new(),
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
