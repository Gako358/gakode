use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use gakode_contracts::{
    McpStatus, ProjectState, ProjectSummary, ToWorker, ToolProgress, WorkerError, WorkerReady,
    WorkerResponse,
};
use gakode_core::{ChatId, ProjectId};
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
    /// True from the moment a generation is claimed until its `run_worker`
    /// has fully ended (child reaped, or never spawned). The only proof
    /// that nothing is alive; `claim_start` requires `!run_active`
    /// regardless of the published state.
    pub(crate) run_active: bool,
    /// Set, in the same lock as the `run_active` check, once `forget` has
    /// committed to removing this entry. A claim made via a handle
    /// obtained before the removal must still be refused.
    pub(crate) removed: bool,
    pub(crate) closing: bool,
    /// Set once an in-progress close exhausts its grace/TERM/grace/KILL
    /// escalation without the child ever confirming exit. Cleared again
    /// only by the matching `end_run()` once it does. Lets waiters fail with
    /// a clear error instead of blocking on a close that may never resolve.
    pub(crate) close_timed_out: bool,
    /// Set by `restart()` when the current generation is live and must be
    /// stopped first. Once that generation's run ends, `end_run` claims the
    /// next generation directly with this jail mode and publishes
    /// `Starting`, never an externally observable `Closed` - so no other
    /// waiter can claim the slot with a different jail mode. A later
    /// `close()`/`forget()` clears it again; the later request wins.
    pub(crate) pending_restart: Option<bool>,
    /// How far the current close's TERM/KILL escalation has gone (0 = none,
    /// 1 = TERM sent, 2 = KILL sent). Several waiters (e.g. `close()` and an
    /// idle `stop_if_idle()`, or a start timeout escalating itself) can
    /// race to end the same run; only the first to reach a stage actually
    /// sends its signal, so the worker is never signalled twice for the
    /// same step. Reset on every fresh claim.
    pub(crate) escalation_stage: u8,
    /// When the last automatic restart happened (ms), so at most one is allowed
    /// per `Limits::restart_window` instead of resetting on every `Ready`.
    pub(crate) last_auto_restart: Option<u64>,
    pub(crate) child_pid: Option<u32>,
    /// The last line the current (or just-ended) attempt wrote to stderr; used
    /// as the failure message so the user sees the real reason (IF-12).
    pub(crate) last_stderr_line: Option<String>,
    /// Increments on every start attempt. A `stop_if_idle` ticket only
    /// matches this exact generation.
    pub(crate) generation: u64,
    /// The highest generation `end_run` has confirmed `Closed` (not moved on
    /// through a restart). A stop is only confirmed when this is at least
    /// the generation that was being closed.
    pub(crate) last_closed_generation: u64,
    /// Increments on every open/ready/restart/non-cleanup worker admission
    /// within the current generation, including ones admitted while a
    /// last-chat cleanup is in flight. A ticket stale against the current
    /// epoch means real activity happened since it was issued.
    pub(crate) epoch: u64,
    /// Monotonic counter versioning `background_owners` entries, so an
    /// EndChat can tell whether a newer background-job admission raced it.
    pub(crate) job_seq: u64,
    /// Chats with a possibly still-running `gakode__shell_command`
    /// background job in the current generation, each tagged with the
    /// `job_seq` value as of its most recent admission. Cleared only by a
    /// successful matching `EndChat` with no newer admission in between, or
    /// by a fresh generation starting.
    pub(crate) background_owners: HashMap<ChatId, u64>,
}

pub(crate) struct Shared {
    pub(crate) id: ProjectId,
    pub(crate) root: PathBuf,
    pub(crate) name: String,
    /// Lock order when more than one lock is held at once, across the
    /// whole crate: `ProjectService::projects`, then `mutable`, then
    /// `to_worker`, then `pending`.
    pub(crate) mutable: Mutex<Mutable>,
    pub(crate) state_tx: watch::Sender<ProjectState>,
    pub(crate) to_worker: Mutex<Option<mpsc::UnboundedSender<ToWorker>>>,
    pub(crate) pending: Mutex<HashMap<u64, Pending>>,
    pub(crate) next_id: AtomicU64,
    /// Test-only admission seam: if set, `ProjectService::worker` consumes
    /// and runs it once, right after the readiness wait and before the
    /// admission claim, so tests can land a close/restart in that exact
    /// window without timing.
    #[cfg(test)]
    pub(crate) admission_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test-only start seam: if set, `run_worker` consumes and runs it once,
    /// right before spawning the child, so tests can land a close in that
    /// exact window (before any pid exists) without timing.
    #[cfg(test)]
    pub(crate) start_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test-only forget seam: if set, `ProjectService::forget` consumes and
    /// runs it once, right after its stop is confirmed and before it takes
    /// the `projects` lock, so tests can land a concurrent open() in that
    /// exact window without timing.
    #[cfg(test)]
    pub(crate) forget_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test-only escalation seam: if set, `escalate_until_closed` consumes
    /// and runs it once, right after its last wait ends and before it
    /// marks a close as timed out, so tests can land a concurrent exit in
    /// that exact window without timing.
    #[cfg(test)]
    pub(crate) timeout_mark_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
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
                run_active: false,
                removed: false,
                closing: false,
                close_timed_out: false,
                pending_restart: None,
                escalation_stage: 0,
                last_auto_restart: None,
                child_pid: None,
                last_stderr_line: None,
                generation: 0,
                last_closed_generation: 0,
                epoch: 0,
                job_seq: 0,
                background_owners: HashMap::new(),
            }),
            state_tx,
            to_worker: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            #[cfg(test)]
            admission_hook: Mutex::new(None),
            #[cfg(test)]
            start_hook: Mutex::new(None),
            #[cfg(test)]
            forget_hook: Mutex::new(None),
            #[cfg(test)]
            timeout_mark_hook: Mutex::new(None),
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
