use std::collections::{BTreeMap, HashSet};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use gakode_contracts::{
    OpenMode, ProjectState, ProjectSummary, Projects, ServiceError, Settings, SettingsHandle,
    ToWorker, ToolProgress, WorkerError, WorkerReady, WorkerRequest, WorkerResponse,
};
use gakode_core::{Paths, ProjectId};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::limits::Limits;
use crate::shared::{Pending, Shared, now_ms, project_name};
use crate::supervisor;

pub struct ProjectService {
    settings: Arc<SettingsHandle>,
    paths: Paths,
    limits: Limits,
    /// Locked first of any lock in the crate; see `Shared::mutable`'s doc
    /// for the full order.
    projects: Mutex<BTreeMap<ProjectId, Arc<Shared>>>,
    summary_tx: watch::Sender<Vec<ProjectSummary>>,
    summary_rx: watch::Receiver<Vec<ProjectSummary>>,
    client_env: Mutex<BTreeMap<String, String>>,
    self_weak: Weak<ProjectService>,
}

#[derive(Serialize, Deserialize)]
struct PersistedProject {
    root: PathBuf,
    last_used: u64,
}

impl ProjectService {
    pub fn new(settings: Arc<SettingsHandle>, paths: Paths) -> Result<Arc<Self>, ServiceError> {
        Self::with_limits(settings, paths, Limits::default())
    }

    /// Same contract as `new`, with injectable timing so tests stay fast.
    pub fn with_limits(
        settings: Arc<SettingsHandle>,
        paths: Paths,
        limits: Limits,
    ) -> Result<Arc<Self>, ServiceError> {
        let (summary_tx, summary_rx) = watch::channel(Vec::new());
        let service = Arc::new_cyclic(|weak| Self {
            settings,
            paths,
            limits,
            projects: Mutex::new(BTreeMap::new()),
            summary_tx,
            summary_rx,
            client_env: Mutex::new(BTreeMap::new()),
            self_weak: weak.clone(),
        });
        service.load_persisted();
        service.republish();
        Ok(service)
    }

    fn load_persisted(&self) {
        let Ok(bytes) = std::fs::read(self.paths.projects()) else {
            return;
        };
        let Ok(list) = serde_json::from_slice::<Vec<PersistedProject>>(&bytes) else {
            return;
        };
        let settings = self.settings.current();
        let mut map = self.projects.lock().unwrap();
        for p in list {
            let id = ProjectId::from_root(&p.root);
            let profile = settings.project(&p.root).1;
            let shared = Shared::new(
                id.clone(),
                p.root.clone(),
                project_name(&p.root),
                profile,
                p.last_used,
            );
            map.insert(id, shared);
        }
    }

    /// Writes projects.json to a 0600 temporary file and renames it into place,
    /// so a crash never leaves a partial or world-readable file (M1-AC-16).
    fn persist(&self) -> io::Result<()> {
        let list: Vec<PersistedProject> = self
            .projects
            .lock()
            .unwrap()
            .values()
            .map(|s| PersistedProject {
                root: s.root.clone(),
                last_used: s.mutable.lock().unwrap().last_used,
            })
            .collect();
        let bytes = serde_json::to_vec_pretty(&list).map_err(io::Error::other)?;
        let path = self.paths.projects();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = PathBuf::from(format!("{}.tmp", path.display()));
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    fn persist_or_fail(&self) -> Result<(), ServiceError> {
        self.persist().map_err(|e| {
            tracing::error!(error = %e, "failed to persist projects.json");
            ServiceError::Failed {
                message: format!("failed to save projects.json: {e}"),
            }
        })
    }

    pub(crate) fn republish(&self) {
        let list: Vec<ProjectSummary> = self
            .projects
            .lock()
            .unwrap()
            .values()
            .map(|s| s.summary())
            .collect();
        let _ = self.summary_tx.send(list);
    }

    fn get(&self, id: &ProjectId) -> Result<Arc<Shared>, ServiceError> {
        self.projects
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or(ServiceError::NotFound)
    }

    /// Under one `projects` lock: returns the existing entry for `id`, or
    /// inserts and returns a fresh one. Two callers racing here never both
    /// insert - the second always gets back what the first inserted.
    fn get_or_insert(&self, id: &ProjectId, root: &Path) -> Arc<Shared> {
        let mut map = self.projects.lock().unwrap();
        if let Some(existing) = map.get(id) {
            return existing.clone();
        }
        let profile = self.settings.current().project(root).1;
        let shared = Shared::new(
            id.clone(),
            root.to_path_buf(),
            project_name(root),
            profile,
            now_ms(),
        );
        map.insert(id.clone(), shared.clone());
        shared
    }

    pub(crate) fn settings_snapshot(&self) -> Arc<Settings> {
        self.settings.current()
    }

    pub(crate) fn client_env_snapshot(&self) -> BTreeMap<String, String> {
        self.client_env.lock().unwrap().clone()
    }

    fn claim_and_spawn(&self, shared: Arc<Shared>, jailed: bool) {
        if let Some(generation) = supervisor::claim_start(&shared, jailed) {
            self.republish();
            let ps = self.self_weak.clone();
            let limits = self.limits;
            tokio::spawn(supervisor::run_worker(
                ps, shared, limits, jailed, generation,
            ));
        }
    }

    /// If a close is in progress (in any state), waits until it ends or
    /// `cancel` fires, so a caller never treats a run mid-teardown as
    /// usable. Returns an error, without waiting further, once the close
    /// itself reports it timed out. A project that was never closing
    /// returns immediately.
    async fn await_closing_done(
        &self,
        shared: &Arc<Shared>,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerError> {
        let mut rx = shared.state_tx.subscribe();
        loop {
            if shared.mutable.lock().unwrap().close_timed_out {
                return Err(WorkerError::Crashed {
                    message: "closing the project timed out; the worker may still be running"
                        .into(),
                });
            }
            if !shared.mutable.lock().unwrap().closing {
                return Ok(());
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                }
                _ = cancel.cancelled() => return Err(WorkerError::Cancelled),
            }
        }
    }

    /// Claims a fresh start only from `Closed`; a no-op otherwise
    /// (`Starting`, `Ready`, or `Failed` - a `Failed` project is never
    /// auto-restarted by a call or `ready()`, only `open()`/`restart()` do
    /// that). Does not wait out an in-progress close; callers do that
    /// first via `await_closing_done`.
    async fn ensure_started(&self, shared: &Arc<Shared>) {
        if matches!(*shared.state_tx.borrow(), ProjectState::Closed) {
            let jailed = self.settings.current().config.jail.enable;
            self.claim_and_spawn(shared.clone(), jailed);
        }
    }

    async fn await_ready_or_fail(
        &self,
        shared: &Arc<Shared>,
        cancel: &CancellationToken,
    ) -> Result<(), WorkerError> {
        let mut rx = shared.state_tx.subscribe();
        loop {
            if cancel.is_cancelled() {
                return Err(WorkerError::Cancelled);
            }
            if shared.mutable.lock().unwrap().close_timed_out {
                return Err(WorkerError::Crashed {
                    message: "closing the project timed out; the worker may still be running"
                        .into(),
                });
            }
            if shared.mutable.lock().unwrap().removed {
                return Err(WorkerError::Crashed {
                    message: "unknown project".into(),
                });
            }
            let state = rx.borrow().clone();
            match state {
                ProjectState::Ready => return Ok(()),
                ProjectState::Failed { failure } => {
                    return Err(WorkerError::Crashed {
                        message: failure.message,
                    });
                }
                ProjectState::Closed => {
                    return Err(WorkerError::Crashed {
                        message: "project is closed".into(),
                    });
                }
                ProjectState::Starting { .. } => {}
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Err(WorkerError::Crashed {
                            message: "project service stopped".into(),
                        });
                    }
                }
                _ = cancel.cancelled() => return Err(WorkerError::Cancelled),
            }
        }
    }
}

#[async_trait]
impl Projects for ProjectService {
    fn watch(&self) -> watch::Receiver<Vec<ProjectSummary>> {
        self.summary_rx.clone()
    }

    async fn open(&self, root: PathBuf, mode: OpenMode) -> Result<ProjectId, ServiceError> {
        let root = tokio::fs::canonicalize(&root)
            .await
            .map_err(|_| ServiceError::Invalid {
                message: "root does not exist".into(),
            })?;
        let jailed = match mode {
            OpenMode::Default => self.settings.current().config.jail.enable,
            OpenMode::Unjailed { confirmed: true } => false,
            OpenMode::Unjailed { confirmed: false } => return Err(ServiceError::NeedsConfirmation),
        };
        let id = ProjectId::from_root(&root);
        let mut shared = self.get_or_insert(&id, &root);
        loop {
            {
                let mut m = shared.mutable.lock().unwrap();
                m.last_used = now_ms();
                m.epoch += 1;
            }
            self.persist_or_fail()?;
            self.republish();
            self.await_closing_done(&shared, &CancellationToken::new())
                .await
                .map_err(worker_err_to_service)?;
            if !shared.mutable.lock().unwrap().removed {
                break;
            }
            // The handle was removed by a concurrent forget() while we
            // waited; get the entry that replaced it (ours or another
            // open()'s) and wait on that one too, since it may itself
            // still be closing.
            shared = self.get_or_insert(&id, &root);
        }
        self.claim_and_spawn(shared, jailed);
        Ok(id)
    }

    async fn close(&self, id: &ProjectId) -> Result<(), ServiceError> {
        let shared = self.get(id)?;
        let confirmed = supervisor::stop_project(self.self_weak.clone(), shared, self.limits).await;
        self.republish();
        if confirmed {
            Ok(())
        } else {
            Err(ServiceError::Busy)
        }
    }

    async fn restart(&self, id: &ProjectId) -> Result<(), ServiceError> {
        let shared = self.get(id)?;
        let jailed = shared.mutable.lock().unwrap().jailed;
        match supervisor::begin_restart(&shared, jailed) {
            supervisor::CloseOutcome::Claimed(generation, jailed) => {
                self.republish();
                let ps = self.self_weak.clone();
                let limits = self.limits;
                tokio::spawn(supervisor::run_worker(
                    ps, shared, limits, jailed, generation,
                ));
                Ok(())
            }
            supervisor::CloseOutcome::InProgress(generation) => {
                self.republish();
                let ended = supervisor::escalate_until_closed(
                    self.self_weak.clone(),
                    shared.clone(),
                    self.limits,
                    generation,
                )
                .await;
                self.republish();
                if !ended {
                    let mut m = shared.mutable.lock().unwrap();
                    if m.pending_restart == Some(jailed) {
                        m.pending_restart = None;
                    }
                    return Err(ServiceError::Busy);
                }
                Ok(())
            }
            supervisor::CloseOutcome::Resolved => Err(ServiceError::NotFound),
        }
    }

    async fn forget(&self, id: &ProjectId) -> Result<(), ServiceError> {
        let shared = self.get(id)?;
        let confirmed =
            supervisor::stop_project(self.self_weak.clone(), shared.clone(), self.limits).await;
        self.republish();
        if !confirmed {
            return Err(ServiceError::Busy);
        }
        #[cfg(test)]
        if let Some(hook) = shared.forget_hook.lock().unwrap().take() {
            hook();
        }
        {
            // `projects` locked first, then `mutable`: a concurrent open()
            // taking the same order can never observe this entry marked
            // removed while it is still reachable in the map.
            let mut map = self.projects.lock().unwrap();
            if !map
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, &shared))
            {
                // Already replaced (another forget() won first, or this
                // one is stale): leave the map alone.
                return Ok(());
            }
            let mut m = shared.mutable.lock().unwrap();
            if m.run_active {
                return Err(ServiceError::Busy);
            }
            m.removed = true;
            drop(m);
            map.remove(id);
        }
        self.persist_or_fail()?;
        self.republish();
        Ok(())
    }

    async fn discover(&self) -> Result<Vec<PathBuf>, ServiceError> {
        let settings = self.settings.current();
        if settings.config.projects.discover.is_empty() {
            return Err(ServiceError::Invalid {
                message: "no project roots set (projects.discover)".into(),
            });
        }
        let known: HashSet<PathBuf> = self
            .projects
            .lock()
            .unwrap()
            .values()
            .map(|s| s.root.clone())
            .collect();
        let mut out = Vec::new();
        let mut unreadable: Option<(PathBuf, io::Error)> = None;
        for dir in &settings.config.projects.discover {
            let mut rd = match tokio::fs::read_dir(dir).await {
                Ok(rd) => rd,
                Err(e) => {
                    if unreadable.is_none() {
                        unreadable = Some((dir.clone(), e));
                    }
                    continue;
                }
            };
            while let Ok(Some(entry)) = rd.next_entry().await {
                let is_dir = matches!(entry.file_type().await, Ok(ft) if ft.is_dir());
                if !is_dir {
                    continue;
                }
                let path = tokio::fs::canonicalize(entry.path())
                    .await
                    .unwrap_or_else(|_| entry.path());
                if !known.contains(&path) {
                    out.push(path);
                }
            }
        }
        out.sort();
        out.dedup();
        if out.is_empty()
            && let Some((dir, err)) = unreadable
        {
            return Err(ServiceError::Failed {
                message: format!("cannot read {}: {err}", dir.display()),
            });
        }
        Ok(out)
    }

    async fn worker(
        &self,
        id: &ProjectId,
        req: WorkerRequest,
        progress: Option<mpsc::Sender<ToolProgress>>,
        cancel: CancellationToken,
    ) -> Result<WorkerResponse, WorkerError> {
        let shared = self.get(id).map_err(|_| WorkerError::Crashed {
            message: "unknown project".into(),
        })?;
        if cancel.is_cancelled() {
            return Err(WorkerError::Cancelled);
        }

        let end_chat_target = match &req {
            WorkerRequest::EndChat { chat } => Some(chat.clone()),
            _ => None,
        };
        let is_end_chat = end_chat_target.is_some();
        let background_chat = match &req {
            WorkerRequest::Tool { chat, call, .. }
                if call.name == "gakode__shell_command"
                    && call
                        .args
                        .get("background")
                        .and_then(|v| v.as_str())
                        .is_some() =>
            {
                Some(chat.clone())
            }
            _ => None,
        };

        // A call that meets an in-progress close waits for it, then
        // re-enters this loop once nothing has been sent yet; the
        // admission check below can also loop back here if a close is
        // claimed after the readiness wait but before the claim.
        let (call_id, generation, expected_marker, mut rx) = loop {
            self.await_closing_done(&shared, &cancel).await?;
            if cancel.is_cancelled() {
                return Err(WorkerError::Cancelled);
            }

            if is_end_chat
                && matches!(
                    *shared.state_tx.borrow(),
                    ProjectState::Closed | ProjectState::Failed { .. }
                )
            {
                return Ok(WorkerResponse::Done);
            }
            if !is_end_chat {
                self.ensure_started(&shared).await;
            }
            self.await_ready_or_fail(&shared, &cancel).await?;
            if cancel.is_cancelled() {
                return Err(WorkerError::Cancelled);
            }
            #[cfg(test)]
            if let Some(hook) = shared.admission_hook.lock().unwrap().take() {
                hook();
            }

            let call_id = shared
                .next_id
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (tx, rx) = oneshot::channel();
            let mut m = shared.mutable.lock().unwrap();
            if is_end_chat
                && matches!(
                    *shared.state_tx.borrow(),
                    ProjectState::Closed | ProjectState::Failed { .. }
                )
            {
                drop(m);
                return Ok(WorkerResponse::Done);
            }
            if m.closing {
                drop(m);
                continue;
            }
            let sender = shared.to_worker.lock().unwrap().clone();
            let Some(sender) = sender else {
                return Err(WorkerError::Crashed {
                    message: "worker is not running".into(),
                });
            };
            if !is_end_chat {
                m.epoch += 1;
            }
            let expected_marker = if let Some(chat) = &background_chat {
                m.job_seq += 1;
                let seq = m.job_seq;
                m.background_owners.insert(chat.clone(), seq);
                Some(seq)
            } else {
                end_chat_target
                    .as_ref()
                    .and_then(|c| m.background_owners.get(c).copied())
            };
            let generation = m.generation;
            shared
                .pending
                .lock()
                .unwrap()
                .insert(call_id, Pending { tx, progress });
            let sent = sender.send(ToWorker::Request { id: call_id, req });
            drop(m);
            if sent.is_err() {
                shared.pending.lock().unwrap().remove(&call_id);
                return Err(WorkerError::Crashed {
                    message: "worker channel closed".into(),
                });
            }
            break (call_id, generation, expected_marker, rx);
        };

        let result = tokio::select! {
            res = &mut rx => {
                res.unwrap_or_else(|_| Err(WorkerError::Crashed { message: "worker channel closed".into() }))
            }
            _ = cancel.cancelled() => {
                // Every started call still gets a result: send Cancel, then wait for the real outcome.
                if let Some(sender) = shared.to_worker.lock().unwrap().clone() {
                    let _ = sender.send(ToWorker::Cancel { id: call_id });
                }
                rx.await.unwrap_or_else(|_| {
                    Err(WorkerError::Crashed {
                        message: "worker channel closed".into(),
                    })
                })
            }
        };
        // Only a successful, matched EndChat clears its owner marker, and
        // only if no newer background-job admission raced it (its job_seq
        // would then differ) and the generation it was sent to is still
        // current.
        if let (Some(chat), Ok(WorkerResponse::Done)) = (&end_chat_target, &result) {
            let mut m = shared.mutable.lock().unwrap();
            if m.generation == generation
                && m.background_owners.get(chat).copied() == expected_marker
            {
                m.background_owners.remove(chat);
            }
        }
        result
    }

    async fn ready(&self, id: &ProjectId) -> Result<WorkerReady, WorkerError> {
        let shared = self.get(id).map_err(|_| WorkerError::Crashed {
            message: "unknown project".into(),
        })?;
        self.await_closing_done(&shared, &CancellationToken::new())
            .await?;
        self.ensure_started(&shared).await;
        self.await_ready_or_fail(&shared, &CancellationToken::new())
            .await?;
        let mut m = shared.mutable.lock().unwrap();
        m.epoch += 1;
        m.ready_data.clone().ok_or_else(|| WorkerError::Crashed {
            message: "not ready".into(),
        })
    }

    fn set_client_env(&self, env: BTreeMap<String, String>) {
        *self.client_env.lock().unwrap() = env;
    }

    async fn shutdown(&self) {
        let shareds: Vec<Arc<Shared>> = self.projects.lock().unwrap().values().cloned().collect();
        let limits = self.limits;
        let ps = self.self_weak.clone();
        let handles: Vec<_> = shareds
            .into_iter()
            .map(|s| tokio::spawn(supervisor::stop_project(ps.clone(), s, limits)))
            .collect();
        // Every project stops at the same time; bound the whole batch so a stuck
        // one cannot keep the daemon beyond its own shutdown budget (up to 75 s).
        let _ = tokio::time::timeout(limits.shutdown_budget, async {
            for h in handles {
                let _ = h.await;
            }
        })
        .await;
        self.republish();
    }

    fn idle_ticket(&self, id: &ProjectId) -> Option<(u64, u64)> {
        let shared = self.get(id).ok()?;
        let m = shared.mutable.lock().unwrap();
        if !m.jailed || m.closing {
            return None;
        }
        if !matches!(*shared.state_tx.borrow(), ProjectState::Ready) {
            return None;
        }
        Some((m.generation, m.epoch))
    }

    fn stop_if_idle(&self, id: &ProjectId, ticket: (u64, u64)) -> bool {
        let Ok(shared) = self.get(id) else {
            return false;
        };
        let generation = {
            let mut m = shared.mutable.lock().unwrap();
            if !m.jailed || m.closing {
                return false;
            }
            if (m.generation, m.epoch) != ticket {
                return false;
            }
            if !m.background_owners.is_empty() {
                return false;
            }
            if !matches!(*shared.state_tx.borrow(), ProjectState::Ready) {
                return false;
            }
            let mut to_worker = shared.to_worker.lock().unwrap();
            if !shared.pending.lock().unwrap().is_empty() {
                return false;
            }
            m.closing = true;
            let generation = m.generation;
            let sender = to_worker.take();
            drop(to_worker);
            drop(m);
            if let Some(tx) = sender {
                let _ = tx.send(ToWorker::Shutdown);
            }
            generation
        };
        let ps = self.self_weak.clone();
        let limits = self.limits;
        tokio::spawn(supervisor::escalate_until_closed(
            ps, shared, limits, generation,
        ));
        true
    }
}

fn worker_err_to_service(e: WorkerError) -> ServiceError {
    let message = match e {
        WorkerError::Cancelled => "cancelled".to_string(),
        WorkerError::Timeout => "timed out".to_string(),
        WorkerError::Crashed { message } | WorkerError::Invalid { message } => message,
    };
    ServiceError::Failed { message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_core::ChatId;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    use std::time::Duration;

    fn unique_id() -> u64 {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        COUNTER.fetch_add(1, AtomicOrdering::SeqCst)
    }

    fn fast_limits() -> Limits {
        Limits {
            start_timeout: Duration::from_secs(5),
            stop_grace: Duration::from_millis(5),
            kill_grace: Duration::from_millis(5),
            require_nix_store: false,
            ..Limits::default()
        }
    }

    fn test_service() -> Arc<ProjectService> {
        let dir = std::env::temp_dir().join(format!(
            "gakode-projects-service-unit-{}-{}",
            std::process::id(),
            unique_id()
        ));
        let paths = Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.join("state"),
            runtime_dir: dir.join("runtime"),
        };
        paths.ensure().unwrap();
        let settings = gakode_contracts::testing::test_settings(
            serde_json::json!({
                "worker": "/bin/true",
                "jail": { "enable": true, "launcher": "/bin/true" },
            }),
            Vec::new(),
        );
        ProjectService::with_limits(settings, paths, fast_limits()).unwrap()
    }

    /// Inserts a `Ready`, jailed, generation-1 project directly, bypassing
    /// `open()`: these tests exercise admission/lock-order logic, not real
    /// process spawning.
    fn insert_ready_project(service: &Arc<ProjectService>) -> (ProjectId, Arc<Shared>) {
        let root = std::env::temp_dir().join(format!("gakode-projects-unit-root-{}", unique_id()));
        let id = ProjectId::from_root(&root);
        let shared = Shared::new(id.clone(), root, "p".into(), "default".into(), 0);
        {
            let mut m = shared.mutable.lock().unwrap();
            m.jailed = true;
            m.generation = 1;
            m.run_active = true;
        }
        shared.state_tx.send_replace(ProjectState::Ready);
        service
            .projects
            .lock()
            .unwrap()
            .insert(id.clone(), shared.clone());
        (id, shared)
    }

    #[tokio::test]
    async fn admission_racing_a_close_binds_to_the_fresh_generation() {
        let service = test_service();
        let (id, shared) = insert_ready_project(&service);

        let (old_tx, mut old_rx) = mpsc::unbounded_channel::<ToWorker>();
        *shared.to_worker.lock().unwrap() = Some(old_tx);

        let (new_tx, mut new_rx) = mpsc::unbounded_channel::<ToWorker>();
        let hook_shared = shared.clone();
        *shared.admission_hook.lock().unwrap() = Some(Box::new(move || {
            let mut m = hook_shared.mutable.lock().unwrap();
            m.closing = false;
            m.generation = 2;
            m.background_owners.clear();
            drop(m);
            *hook_shared.to_worker.lock().unwrap() = Some(new_tx);
        }));

        let call = {
            let service = service.clone();
            let id = id.clone();
            tokio::spawn(async move {
                service
                    .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                    .await
            })
        };

        let frame = new_rx
            .recv()
            .await
            .expect("the request must reach the fresh generation");
        let call_id = match frame {
            ToWorker::Request {
                id,
                req: WorkerRequest::Context,
            } => id,
            other => panic!("unexpected frame: {other:?}"),
        };
        assert!(
            old_rx.try_recv().is_err(),
            "must not also have been sent to the superseded generation"
        );

        let tx = shared.pending.lock().unwrap().remove(&call_id).unwrap().tx;
        let _ = tx.send(Ok(WorkerResponse::Context { files: Vec::new() }));

        let result = call.await.unwrap();
        assert_eq!(result, Ok(WorkerResponse::Context { files: Vec::new() }));
    }

    #[tokio::test]
    async fn end_chat_racing_a_confirmed_close_returns_done_without_spawning() {
        let service = test_service();
        let (id, shared) = insert_ready_project(&service);
        let (old_tx, _old_rx) = mpsc::unbounded_channel::<ToWorker>();
        *shared.to_worker.lock().unwrap() = Some(old_tx);

        let hook_shared = shared.clone();
        *shared.admission_hook.lock().unwrap() = Some(Box::new(move || {
            hook_shared.mutable.lock().unwrap().closing = false;
            *hook_shared.to_worker.lock().unwrap() = None;
            hook_shared.state_tx.send_replace(ProjectState::Closed);
        }));

        let result = service
            .worker(
                &id,
                WorkerRequest::EndChat {
                    chat: ChatId::new(),
                },
                None,
                CancellationToken::new(),
            )
            .await;
        assert_eq!(result, Ok(WorkerResponse::Done));
        assert_eq!(
            shared.mutable.lock().unwrap().generation,
            1,
            "must not have spawned a replacement worker"
        );
    }

    #[tokio::test]
    async fn ready_bumps_the_epoch_and_invalidates_a_ticket() {
        let service = test_service();
        let (id, shared) = insert_ready_project(&service);
        shared.mutable.lock().unwrap().ready_data = Some(WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: Vec::new(),
            agents_md: Vec::new(),
        });

        let ticket = service
            .idle_ticket(&id)
            .expect("a ready, jailed, idle project should offer a ticket");
        service.ready(&id).await.unwrap();
        assert!(
            !service.stop_if_idle(&id, ticket),
            "ready() must invalidate the ticket's epoch"
        );
    }

    #[tokio::test]
    async fn a_close_that_never_confirms_exit_surfaces_an_error_and_blocks_a_second_worker() {
        let service = test_service();
        let (_id, shared) = insert_ready_project(&service);
        {
            let mut m = shared.mutable.lock().unwrap();
            m.closing = true;
            m.child_pid = None;
        }

        let confirmed =
            supervisor::escalate_until_closed(Weak::new(), shared.clone(), fast_limits(), 1).await;
        assert!(!confirmed);
        assert!(shared.mutable.lock().unwrap().close_timed_out);

        let err = service
            .await_closing_done(&shared, &CancellationToken::new())
            .await;
        assert!(matches!(err, Err(WorkerError::Crashed { .. })), "{err:?}");
        assert_eq!(
            shared.mutable.lock().unwrap().generation,
            1,
            "no second worker must have started"
        );
    }

    #[tokio::test]
    async fn a_close_landing_before_the_pid_is_known_ends_closed_with_no_surviving_child() {
        let dir = std::env::temp_dir().join(format!(
            "gakode-projects-service-unit-starthook-{}-{}",
            std::process::id(),
            unique_id()
        ));
        let paths = Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.join("state"),
            runtime_dir: dir.join("runtime"),
        };
        paths.ensure().unwrap();
        let marker = dir.join("marker");
        let worker = dir.join("worker.sh");
        std::fs::write(
            &worker,
            format!("#!/bin/sh\necho ran >> \"{}\"\n", marker.display()),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&worker).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&worker, perms).unwrap();

        let settings = gakode_contracts::testing::test_settings(
            serde_json::json!({
                "worker": worker,
                "jail": { "enable": false, "launcher": "/bin/true" },
            }),
            Vec::new(),
        );
        let service = ProjectService::with_limits(settings, paths, fast_limits()).unwrap();

        let root = dir.join("proj");
        let id = ProjectId::from_root(&root);
        let shared = Shared::new(id.clone(), root, "p".into(), "default".into(), 0);
        service
            .projects
            .lock()
            .unwrap()
            .insert(id.clone(), shared.clone());

        let hook_shared = shared.clone();
        *shared.start_hook.lock().unwrap() = Some(Box::new(move || {
            hook_shared.mutable.lock().unwrap().closing = true;
        }));

        let generation = supervisor::claim_start(&shared, false).expect("nothing live yet");
        supervisor::run_worker(
            service.self_weak.clone(),
            shared.clone(),
            service.limits,
            false,
            generation,
        )
        .await;

        assert!(
            matches!(*shared.state_tx.borrow(), ProjectState::Closed),
            "{:?}",
            *shared.state_tx.borrow()
        );
        assert!(!marker.exists(), "the child must never have been spawned");
        assert_eq!(
            shared.mutable.lock().unwrap().generation,
            1,
            "no respawn without a pending restart"
        );
    }

    #[tokio::test]
    async fn forget_after_an_unconfirmed_close_keeps_the_entry() {
        let service = test_service();
        let (id, _shared) = insert_ready_project(&service);
        // No `to_worker` sender and no `child_pid` were ever set, so
        // nothing can ever be signalled or confirmed.
        let result = service.forget(&id).await;
        assert!(matches!(result, Err(ServiceError::Busy)), "{result:?}");
        assert!(
            service.projects.lock().unwrap().contains_key(&id),
            "an unconfirmed close must not remove the project"
        );
    }

    #[tokio::test]
    async fn a_waiter_in_ready_errors_once_a_stop_is_marked_as_timed_out_during_starting() {
        let service = test_service();
        let root = std::env::temp_dir().join(format!("gakode-projects-unit-root-{}", unique_id()));
        let id = ProjectId::from_root(&root);
        let shared = Shared::new(id.clone(), root, "p".into(), "default".into(), 0);
        {
            let mut m = shared.mutable.lock().unwrap();
            m.generation = 1;
            m.run_active = true;
        }
        shared.state_tx.send_replace(ProjectState::Starting {
            since: 0,
            detail: "launching".into(),
        });
        service
            .projects
            .lock()
            .unwrap()
            .insert(id.clone(), shared.clone());

        let call = {
            let service = service.clone();
            let id = id.clone();
            tokio::spawn(async move { service.ready(&id).await })
        };
        tokio::task::yield_now().await;

        shared.mutable.lock().unwrap().close_timed_out = true;
        shared.state_tx.send_modify(|_| {});

        let result = call.await.unwrap();
        assert!(
            matches!(result, Err(WorkerError::Crashed { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_claim_after_removal_is_refused_and_open_creates_a_working_fresh_entry() {
        use gakode_contracts::FromWorker;

        let dir = std::env::temp_dir().join(format!(
            "gakode-projects-service-unit-removed-{}-{}",
            std::process::id(),
            unique_id()
        ));
        let paths = Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.join("state"),
            runtime_dir: dir.join("runtime"),
        };
        paths.ensure().unwrap();

        let ready = dir.join("ready.bin");
        let body = serde_json::to_vec(&FromWorker::Ready {
            ready: WorkerReady {
                protocol: 1,
                tools: Vec::new(),
                mcp: Vec::new(),
                agents_md: Vec::new(),
            },
        })
        .unwrap();
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        std::fs::write(&ready, frame).unwrap();

        let worker = dir.join("worker.sh");
        std::fs::write(
            &worker,
            format!(
                "#!/bin/sh\ncat \"{}\"\ntrap 'exit 0' TERM\ncat >/dev/null\n",
                ready.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&worker).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&worker, perms).unwrap();

        let settings = gakode_contracts::testing::test_settings(
            serde_json::json!({
                "worker": worker,
                "jail": { "enable": false, "launcher": "/bin/true" },
            }),
            Vec::new(),
        );
        let service = ProjectService::with_limits(settings, paths, fast_limits()).unwrap();
        if let Ok(path) = std::env::var("PATH") {
            service.set_client_env(BTreeMap::from([("PATH".to_string(), path)]));
        }

        let root = dir.join("proj");
        std::fs::create_dir_all(&root).unwrap();

        let id = service.open(root.clone(), OpenMode::Default).await.unwrap();
        service.ready(&id).await.unwrap();

        let stale_shared = service.projects.lock().unwrap().get(&id).unwrap().clone();

        service.close(&id).await.unwrap();
        service.forget(&id).await.unwrap();

        assert!(
            supervisor::claim_start(&stale_shared, false).is_none(),
            "a claim via a handle held before removal must be refused"
        );

        let id2 = service.open(root, OpenMode::Default).await.unwrap();
        assert_eq!(
            id2, id,
            "open must create a working fresh entry for the same root"
        );
        service.ready(&id2).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_racing_forget_between_confirmed_stop_and_removal_ends_with_one_live_worker_or_busy()
     {
        use gakode_contracts::FromWorker;

        let dir = std::env::temp_dir().join(format!(
            "gakode-projects-service-unit-forgetrace-{}-{}",
            std::process::id(),
            unique_id()
        ));
        let paths = Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.join("state"),
            runtime_dir: dir.join("runtime"),
        };
        paths.ensure().unwrap();

        let ready = dir.join("ready.bin");
        let body = serde_json::to_vec(&FromWorker::Ready {
            ready: WorkerReady {
                protocol: 1,
                tools: Vec::new(),
                mcp: Vec::new(),
                agents_md: Vec::new(),
            },
        })
        .unwrap();
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        std::fs::write(&ready, frame).unwrap();

        let counter = dir.join("count");
        let worker = dir.join("worker.sh");
        std::fs::write(
            &worker,
            format!(
                "#!/bin/sh\necho spawn >> \"$COUNTER_FILE\"\ncat \"{}\"\ntrap 'exit 0' TERM\ncat >/dev/null\n",
                ready.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&worker).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&worker, perms).unwrap();

        let settings = gakode_contracts::testing::test_settings(
            serde_json::json!({
                "worker": worker,
                "jail": { "enable": false, "launcher": "/bin/true" },
            }),
            Vec::new(),
        );
        let service = ProjectService::with_limits(settings, paths, fast_limits()).unwrap();
        if let Ok(path) = std::env::var("PATH") {
            service.set_client_env(BTreeMap::from([
                ("PATH".to_string(), path),
                ("COUNTER_FILE".to_string(), counter.display().to_string()),
            ]));
        }

        let root = dir.join("proj");
        std::fs::create_dir_all(&root).unwrap();

        let id = service.open(root.clone(), OpenMode::Default).await.unwrap();
        service.ready(&id).await.unwrap();
        service.close(&id).await.unwrap();
        // Only spawns from the race below must count.
        std::fs::write(&counter, "").unwrap();

        let shared = service.projects.lock().unwrap().get(&id).unwrap().clone();

        // Consumed once (`forget_hook` is a `take()`-once seam), so only
        // the first forget below can ever reach it: it signals that it
        // landed in the window between its confirmed stop and its
        // removal, then blocks there - holding no lock - until released.
        let (reached_tx, reached_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        *shared.forget_hook.lock().unwrap() = Some(Box::new(move || {
            let _ = reached_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        }));

        let first_forget = {
            let service = service.clone();
            let id = id.clone();
            tokio::spawn(async move { service.forget(&id).await })
        };

        reached_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the first forget must reach its hook");

        // Only now, with the first forget confirmed and parked, does a
        // second removal run to completion: it actually removes the
        // still-unremoved entry. This replicates `forget()`'s own
        // critical section directly: a second `forget()` call would
        // block on `shared.forget_hook.lock()`, held for the whole
        // `hook()` call by Rust's if-let temporary lifetime extension.
        {
            let mut map = service.projects.lock().unwrap();
            assert!(
                map.get(&id)
                    .is_some_and(|current| Arc::ptr_eq(current, &shared)),
                "the entry must still be the one the first forget is holding"
            );
            let mut m = shared.mutable.lock().unwrap();
            assert!(!m.run_active, "nothing has claimed it yet");
            m.removed = true;
            drop(m);
            map.remove(&id);
        }
        service.persist_or_fail().unwrap();
        service.republish();
        assert!(!service.projects.lock().unwrap().contains_key(&id));

        // open() finds nothing for this root now and starts a fresh
        // worker on a brand new entry.
        let id2 = tokio::time::timeout(
            Duration::from_secs(5),
            service.open(root, OpenMode::Default),
        )
        .await
        .expect("open must not hang")
        .unwrap();
        assert_eq!(id2, id);
        // Waits for the real worker to actually run (not just be claimed):
        // the script writes to COUNTER_FILE before it emits its ready
        // frame, so this never returns before that write has happened.
        tokio::time::timeout(Duration::from_secs(5), service.ready(&id2))
            .await
            .expect("ready must not hang")
            .unwrap();

        release_tx.send(()).unwrap();
        let first_result = tokio::time::timeout(Duration::from_secs(5), first_forget)
            .await
            .expect("the first forget must not hang")
            .unwrap();
        assert_eq!(
            first_result,
            Ok(()),
            "a stale first forget must resolve once it finds the map moved on, not error"
        );

        let fresh = service
            .projects
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .expect("the fresh entry from open must still be in the map");
        assert!(
            !fresh.mutable.lock().unwrap().removed,
            "the stale first forget must never mark the fresh entry removed"
        );
        assert!(
            fresh.mutable.lock().unwrap().run_active,
            "the fresh entry's worker must still be the one open() just started"
        );
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1,
            "exactly one start must have been claimed during the race"
        );
    }

    // Calls `get_or_insert` directly: two real, concurrent `open()` calls
    // would race on the same `projects.json.tmp` path in `persist()`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_get_or_insert_after_a_removal_shares_one_entry_and_allows_one_claim() {
        let service = test_service();
        let root = std::env::temp_dir().join(format!("gakode-projects-unit-root-{}", unique_id()));
        let id = ProjectId::from_root(&root);
        // Nothing is in the map for `id`: the state right after a real
        // forget() removed the entry both racers last saw.

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let service = service.clone();
            let id = id.clone();
            let root = root.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                service.get_or_insert(&id, &root)
            }));
        }
        let mut results = Vec::new();
        for t in tasks {
            results.push(t.await.unwrap());
        }

        assert!(
            Arc::ptr_eq(&results[0], &results[1]),
            "both racers must end up sharing the one inserted entry"
        );
        assert_eq!(service.projects.lock().unwrap().len(), 1);
        assert!(
            supervisor::claim_start(&results[0], false).is_some(),
            "the shared fresh entry must still allow exactly one claim"
        );
        assert!(
            supervisor::claim_start(&results[1], false).is_none(),
            "a second claim on the same, now-active entry must be refused - one spawn only"
        );
    }
}
