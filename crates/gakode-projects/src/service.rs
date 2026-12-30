use std::collections::{BTreeMap, HashSet};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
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

    pub(crate) fn settings_snapshot(&self) -> Arc<Settings> {
        self.settings.current()
    }

    pub(crate) fn client_env_snapshot(&self) -> BTreeMap<String, String> {
        self.client_env.lock().unwrap().clone()
    }

    pub(crate) fn spawn_start(&self, shared: Arc<Shared>, jailed: bool) {
        shared.state_tx.send_replace(ProjectState::Starting {
            since: now_ms(),
            detail: "launching".into(),
        });
        shared.mutable.lock().unwrap().jailed = jailed;
        self.republish();
        let ps = self.self_weak.clone();
        let limits = self.limits;
        tokio::spawn(supervisor::run_worker(ps, shared, limits, jailed));
    }

    /// A closed project starts on demand, always through the default (jailed-by-config) path.
    async fn ensure_started(&self, shared: &Arc<Shared>) {
        let needs_start = matches!(*shared.state_tx.borrow(), ProjectState::Closed);
        if needs_start {
            let jailed = self.settings.current().config.jail.enable;
            shared.mutable.lock().unwrap().last_auto_restart = None;
            self.spawn_start(shared.clone(), jailed);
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
        let shared = {
            let mut map = self.projects.lock().unwrap();
            if let Some(existing) = map.get(&id) {
                existing.clone()
            } else {
                let profile = self.settings.current().project(&root).1;
                let shared = Shared::new(
                    id.clone(),
                    root.clone(),
                    project_name(&root),
                    profile,
                    now_ms(),
                );
                map.insert(id.clone(), shared.clone());
                shared
            }
        };
        shared.mutable.lock().unwrap().last_used = now_ms();
        self.persist_or_fail()?;
        self.republish();
        let should_start = matches!(
            *shared.state_tx.borrow(),
            ProjectState::Closed | ProjectState::Failed { .. }
        );
        if should_start {
            shared.mutable.lock().unwrap().last_auto_restart = None;
            self.spawn_start(shared, jailed);
        }
        Ok(id)
    }

    async fn close(&self, id: &ProjectId) -> Result<(), ServiceError> {
        let shared = self.get(id)?;
        supervisor::stop_project(shared, self.limits).await;
        self.republish();
        Ok(())
    }

    async fn restart(&self, id: &ProjectId) -> Result<(), ServiceError> {
        let shared = self.get(id)?;
        let jailed = shared.mutable.lock().unwrap().jailed;
        supervisor::stop_project(shared.clone(), self.limits).await;
        {
            let mut m = shared.mutable.lock().unwrap();
            m.closing = false;
            m.last_auto_restart = None;
        }
        self.spawn_start(shared, jailed);
        Ok(())
    }

    async fn forget(&self, id: &ProjectId) -> Result<(), ServiceError> {
        let shared = self.get(id)?;
        supervisor::stop_project(shared, self.limits).await;
        self.projects.lock().unwrap().remove(id);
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
        self.ensure_started(&shared).await;
        self.await_ready_or_fail(&shared, &cancel).await?;
        if cancel.is_cancelled() {
            return Err(WorkerError::Cancelled);
        }
        let call_id = shared
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        shared
            .pending
            .lock()
            .unwrap()
            .insert(call_id, Pending { tx, progress });
        {
            // Scoped so this clone of the writer channel is dropped once sent: held
            // across the await below, it would keep write_rx.recv() from ever seeing
            // None, so a dead worker's writer_loop (and finish()'s drain_pending)
            // would never run and this call would hang forever instead of crashing.
            if cancel.is_cancelled() {
                shared.pending.lock().unwrap().remove(&call_id);
                return Err(WorkerError::Cancelled);
            }
            let sender = shared.to_worker.lock().unwrap().clone();
            let Some(sender) = sender else {
                shared.pending.lock().unwrap().remove(&call_id);
                return Err(WorkerError::Crashed {
                    message: "worker is not running".into(),
                });
            };
            if sender.send(ToWorker::Request { id: call_id, req }).is_err() {
                shared.pending.lock().unwrap().remove(&call_id);
                return Err(WorkerError::Crashed {
                    message: "worker channel closed".into(),
                });
            }
        }
        let mut rx = rx;
        tokio::select! {
            res = &mut rx => {
                return res.unwrap_or_else(|_| Err(WorkerError::Crashed { message: "worker channel closed".into() }));
            }
            _ = cancel.cancelled() => {}
        }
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

    async fn ready(&self, id: &ProjectId) -> Result<WorkerReady, WorkerError> {
        let shared = self.get(id).map_err(|_| WorkerError::Crashed {
            message: "unknown project".into(),
        })?;
        self.ensure_started(&shared).await;
        self.await_ready_or_fail(&shared, &CancellationToken::new())
            .await?;
        shared
            .mutable
            .lock()
            .unwrap()
            .ready_data
            .clone()
            .ok_or_else(|| WorkerError::Crashed {
                message: "not ready".into(),
            })
    }

    fn set_client_env(&self, env: BTreeMap<String, String>) {
        *self.client_env.lock().unwrap() = env;
    }

    async fn shutdown(&self) {
        let shareds: Vec<Arc<Shared>> = self.projects.lock().unwrap().values().cloned().collect();
        let limits = self.limits;
        let handles: Vec<_> = shareds
            .into_iter()
            .map(|s| tokio::spawn(supervisor::stop_project(s, limits)))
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
}
