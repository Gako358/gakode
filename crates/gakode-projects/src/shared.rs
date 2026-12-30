use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use gakode_contracts::{
    McpStatus, ProjectState, ProjectSummary, ToWorker, ToolProgress, WorkerError, WorkerReady,
    WorkerResponse,
};
use gakode_core::ProjectId;
use tokio::sync::{mpsc, oneshot, watch};

pub(crate) struct Pending {
    pub(crate) tx: oneshot::Sender<Result<WorkerResponse, WorkerError>>,
    pub(crate) progress: Option<mpsc::Sender<ToolProgress>>,
}

pub(crate) struct Mutable {
    pub(crate) jailed: bool,
    pub(crate) profile: String,
    pub(crate) mcp: Vec<McpStatus>,
    pub(crate) warnings: Vec<String>,
    pub(crate) ready_data: Option<WorkerReady>,
    pub(crate) last_used: u64,
    pub(crate) closing: bool,
    /// When the last automatic restart happened (ms), so at most one is allowed
    /// per `Limits::restart_window` instead of resetting on every `Ready`.
    pub(crate) last_auto_restart: Option<u64>,
    pub(crate) child_pid: Option<u32>,
    /// The last line the current (or just-ended) attempt wrote to stderr; used
    /// as the failure message so the user sees the real reason (IF-12).
    pub(crate) last_stderr_line: Option<String>,
}

pub(crate) struct Shared {
    pub(crate) id: ProjectId,
    pub(crate) root: PathBuf,
    pub(crate) name: String,
    pub(crate) mutable: Mutex<Mutable>,
    pub(crate) state_tx: watch::Sender<ProjectState>,
    pub(crate) to_worker: Mutex<Option<mpsc::UnboundedSender<ToWorker>>>,
    pub(crate) pending: Mutex<HashMap<u64, Pending>>,
    pub(crate) next_id: AtomicU64,
}

impl Shared {
    pub(crate) fn new(
        id: ProjectId,
        root: PathBuf,
        name: String,
        profile: String,
        last_used: u64,
    ) -> Arc<Self> {
        let (state_tx, _) = watch::channel(ProjectState::Closed);
        Arc::new(Self {
            id,
            root,
            name,
            mutable: Mutex::new(Mutable {
                jailed: false,
                profile,
                mcp: Vec::new(),
                warnings: Vec::new(),
                ready_data: None,
                last_used,
                closing: false,
                last_auto_restart: None,
                child_pid: None,
                last_stderr_line: None,
            }),
            state_tx,
            to_worker: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        })
    }

    pub(crate) fn summary(&self) -> ProjectSummary {
        let m = self.mutable.lock().unwrap();
        ProjectSummary {
            id: self.id.clone(),
            root: self.root.clone(),
            name: self.name.clone(),
            state: self.state_tx.borrow().clone(),
            jailed: m.jailed,
            profile: m.profile.clone(),
            mcp: m.mcp.clone(),
            warnings: m.warnings.clone(),
            last_used: m.last_used,
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn project_name(root: &Path) -> String {
    root.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project")
        .to_string()
}
