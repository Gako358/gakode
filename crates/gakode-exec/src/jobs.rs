use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gakode_core::ChatId;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{Mutex, Notify};

use crate::process::{strip_credential_env, terminate};

struct JobState {
    description: String,
    output: Vec<u8>,
    read_pos: usize,
    exit_code: Option<i32>,
    finished: bool,
}

struct Job {
    id: String,
    state: Arc<Mutex<JobState>>,
    kill: Arc<Notify>,
}

pub(crate) struct Jobs {
    root: PathBuf,
    output_cap: usize,
    next_id: AtomicU64,
    by_chat: Mutex<HashMap<ChatId, Vec<Job>>>,
}

impl Jobs {
    pub(crate) fn new(root: PathBuf, output_cap: usize) -> Self {
        Self {
            root,
            output_cap: output_cap.max(1),
            next_id: AtomicU64::new(1),
            by_chat: Mutex::new(HashMap::new()),
        }
    }

    /// Spawns `argv` detached from this call; it keeps running after `start`
    /// returns and is only torn down by `kill` or `end_chat`.
    pub(crate) async fn start(
        &self,
        chat: ChatId,
        argv: Vec<String>,
        description: String,
    ) -> String {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst);
        let id = format!("job-{n}");
        let state = Arc::new(Mutex::new(JobState {
            description,
            output: Vec::new(),
            read_pos: 0,
            exit_code: None,
            finished: false,
        }));
        let kill = Arc::new(Notify::new());
        let task_state = state.clone();
        let task_kill = kill.clone();
        let root = self.root.clone();
        let cap = self.output_cap;
        tokio::spawn(async move {
            run_job(argv, root, task_state, task_kill, cap).await;
        });
        self.by_chat
            .lock()
            .await
            .entry(chat)
            .or_default()
            .push(Job {
                id: id.clone(),
                state,
                kill,
            });
        id
    }

    pub(crate) async fn list(&self, chat: &ChatId) -> String {
        let by_chat = self.by_chat.lock().await;
        let Some(jobs) = by_chat.get(chat) else {
            return "no background jobs".to_string();
        };
        if jobs.is_empty() {
            return "no background jobs".to_string();
        }
        let mut lines = Vec::with_capacity(jobs.len());
        for job in jobs {
            let guard = job.state.lock().await;
            let status = match (guard.finished, guard.exit_code) {
                (true, Some(code)) => format!("finished (exit {code})"),
                (true, None) => "finished (killed)".to_string(),
                (false, _) => "running".to_string(),
            };
            lines.push(format!("{} [{}] {}", job.id, status, guard.description));
        }
        lines.join("\n")
    }

    /// Only this chat's own jobs are visible: a different chat gets `None`
    /// for an id it did not start.
    pub(crate) async fn read_output(&self, chat: &ChatId, id: &str) -> Option<String> {
        let by_chat = self.by_chat.lock().await;
        let job = by_chat.get(chat)?.iter().find(|j| j.id == id)?;
        let mut guard = job.state.lock().await;
        let text = String::from_utf8_lossy(&guard.output[guard.read_pos..]).into_owned();
        guard.read_pos = guard.output.len();
        Some(text)
    }

    /// Only this chat's own jobs can be killed: a different chat gets
    /// `false` for an id it did not start.
    pub(crate) async fn kill(&self, chat: &ChatId, id: &str) -> bool {
        let by_chat = self.by_chat.lock().await;
        let Some(job) = by_chat
            .get(chat)
            .and_then(|jobs| jobs.iter().find(|j| j.id == id))
        else {
            return false;
        };
        job.kill.notify_one();
        true
    }

    pub(crate) async fn end_chat(&self, chat: &ChatId) {
        let jobs = self.by_chat.lock().await.remove(chat);
        if let Some(jobs) = jobs {
            for job in jobs {
                job.kill.notify_one();
            }
        }
    }
}

async fn run_job(
    argv: Vec<String>,
    root: PathBuf,
    state: Arc<Mutex<JobState>>,
    kill: Arc<Notify>,
    cap: usize,
) {
    let Some(program) = argv.first() else {
        state.lock().await.finished = true;
        return;
    };
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..]);
    cmd.current_dir(&root);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.process_group(0);
    strip_credential_env(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => {
            state.lock().await.finished = true;
            return;
        }
    };

    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let out_state = state.clone();
    let out_task = tokio::spawn(async move { pump(&mut stdout, out_state, cap).await });
    let err_state = state.clone();
    let err_task = tokio::spawn(async move { pump(&mut stderr, err_state, cap).await });

    let status = tokio::select! {
        status = child.wait() => status.ok(),
        _ = kill.notified() => terminate(&mut child).await,
    };

    let _ = out_task.await;
    let _ = err_task.await;

    let mut guard = state.lock().await;
    guard.exit_code = status.and_then(|s| s.code());
    guard.finished = true;
}

/// Keeps at most `cap` bytes of output, evicting the oldest bytes first so a
/// long-running job cannot grow memory without bound.
async fn pump(
    pipe: &mut (impl tokio::io::AsyncRead + Unpin),
    state: Arc<Mutex<JobState>>,
    cap: usize,
) {
    let mut buf = [0u8; 4096];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut guard = state.lock().await;
                guard.output.extend_from_slice(&buf[..n]);
                if guard.output.len() > cap {
                    let drop_count = guard.output.len() - cap;
                    guard.output.drain(0..drop_count);
                    guard.read_pos = guard.read_pos.saturating_sub(drop_count);
                }
            }
        }
    }
}
