use std::sync::{Arc, Weak};

use gakode_accounts::Accounts;
use gakode_chats::{ChatDeps, ChatService};
use gakode_claude::ClaudeCodeEngine;
use gakode_contracts::{Engines, SettingsHandle};
use gakode_core::Paths;
use gakode_daemon::DaemonParts;
use gakode_engine::NativeEngine;
use gakode_gateway::Gateway;
use gakode_projects::ProjectService;
use gakode_store::JsonlStore;
use gakode_term::TermService;
use tokio_util::sync::CancellationToken;

pub async fn daemon(shutdown: CancellationToken) -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    paths.ensure()?;
    let config = paths.config_file.clone();
    let settings = SettingsHandle::new(Box::new(move || gakode_policy::load_settings(&config)))
        .map_err(anyhow::Error::msg)?;
    let models = Accounts::new(settings.clone(), &paths)?;
    let projects = ProjectService::new(settings.clone(), paths.clone())?;
    let gateway = Gateway::new(projects.clone());
    let engines = Engines {
        native: Arc::new(NativeEngine::new(models.clone())),
        claude: Arc::new(ClaudeCodeEngine::new(
            paths.clone(),
            std::env::current_exe()?,
        )),
    };
    let chats = ChatService::new(ChatDeps {
        settings: settings.clone(),
        store: JsonlStore::open(&paths)?,
        projects: projects.clone(),
        gateway: gateway.clone(),
        attention: gateway.clone(),
        engines,
        models: models.clone(),
    })?;
    let weak: Weak<ChatService> = Arc::downgrade(&chats);
    gateway.set_chats(weak); // before run(): no turn can start earlier
    gakode_daemon::run(
        paths,
        DaemonParts {
            settings,
            models,
            projects,
            chats,
            attention: gateway,
            terminals: TermService::new(),
        },
        shutdown,
    )
    .await?;
    Ok(())
}

pub async fn run_daemon() -> anyhow::Result<()> {
    let shutdown = CancellationToken::new();
    let on_signal = shutdown.clone();
    tokio::spawn(async move {
        wait_for_termination().await;
        on_signal.cancel();
    });
    daemon(shutdown).await
}

async fn wait_for_termination() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    tokio::select! {
        _ = term.recv() => {},
        _ = int.recv() => {},
    }
}
