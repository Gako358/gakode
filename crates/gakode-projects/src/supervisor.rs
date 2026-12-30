use std::sync::{Arc, Weak};

use gakode_contracts::{
    FromWorker, PROTOCOL, ProjectState, StartFailure, StartFailureKind, ToWorker, WorkerError,
    WorkerInit, WorkerResponse,
};
use gakode_core::read_frame;
use tokio::io::BufReader;
use tokio::process::ChildStdout;
use tokio::sync::mpsc;

use crate::launcher::{
    self, build_command, is_in_nix_store, resolve_worker_path, stderr_loop, writer_loop,
};
use crate::limits::Limits;
use crate::service::ProjectService;
use crate::shared::{Pending, Shared, now_ms};

enum ReaderEvent {
    Frame(FromWorker),
    Ended,
}

/// read_frame is not cancel-safe, so it only ever runs in this dedicated task,
/// never inside a select! alongside other futures.
async fn reader_task(mut reader: BufReader<ChildStdout>, tx: mpsc::UnboundedSender<ReaderEvent>) {
    loop {
        match read_frame::<FromWorker, _>(&mut reader).await {
            Ok(Some(msg)) => {
                if tx.send(ReaderEvent::Frame(msg)).is_err() {
                    break;
                }
            }
            _ => {
                let _ = tx.send(ReaderEvent::Ended);
                break;
            }
        }
    }
}

fn fail(shared: &Arc<Shared>, kind: StartFailureKind, message: String, can_open_unjailed: bool) {
    shared.state_tx.send_replace(ProjectState::Failed {
        failure: StartFailure {
            kind,
            message,
            can_open_unjailed,
        },
    });
}

/// IF-12: "can_open_unjailed is true except for BadConfig."
fn can_open_unjailed_for(kind: StartFailureKind) -> bool {
    !matches!(kind, StartFailureKind::BadConfig)
}

fn map_exit_code(code: Option<i32>) -> StartFailureKind {
    match code {
        Some(2) => StartFailureKind::BadConfig,
        Some(3) => StartFailureKind::RootRefused,
        Some(4) => StartFailureKind::JailUnavailable,
        _ => StartFailureKind::WorkerCrashed,
    }
}

/// Fails every in-flight `worker()` call with `Crashed`; called whenever the
/// process behind them has gone away, whether by crash, close or restart.
fn drain_pending(shared: &Arc<Shared>, message: &str) {
    let pending: Vec<Pending> = shared
        .pending
        .lock()
        .unwrap()
        .drain()
        .map(|(_, p)| p)
        .collect();
    for p in pending {
        let _ = p.tx.send(Err(WorkerError::Crashed {
            message: message.to_string(),
        }));
    }
}

pub(crate) async fn run_worker(
    ps: Weak<ProjectService>,
    shared: Arc<Shared>,
    limits: Limits,
    jailed: bool,
) {
    let Some(svc) = ps.upgrade() else { return };
    shared.mutable.lock().unwrap().last_stderr_line = None;

    if jailed && !shared.root.join("flake.nix").exists() {
        fail(
            &shared,
            StartFailureKind::NoFlake,
            format!("{} has no flake.nix", shared.root.display()),
            can_open_unjailed_for(StartFailureKind::NoFlake),
        );
        svc.republish();
        return;
    }

    let settings = svc.settings_snapshot();
    let env = svc.client_env_snapshot();
    let worker_path = match resolve_worker_path(settings.config.worker.as_ref()) {
        Ok(p) => p,
        Err(e) => {
            fail(
                &shared,
                StartFailureKind::BadConfig,
                format!("no worker binary: {e}"),
                can_open_unjailed_for(StartFailureKind::BadConfig),
            );
            svc.republish();
            return;
        }
    };
    if jailed && limits.require_nix_store && !is_in_nix_store(&worker_path) {
        fail(
            &shared,
            StartFailureKind::BadConfig,
            format!(
                "jailed start needs a worker binary in /nix/store, got {}",
                worker_path.display()
            ),
            can_open_unjailed_for(StartFailureKind::BadConfig),
        );
        svc.republish();
        return;
    }

    let mut cmd = build_command(
        &settings.config.jail.launcher,
        &worker_path,
        jailed,
        &shared.root,
        &env,
    );
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            fail(
                &shared,
                StartFailureKind::WorkerCrashed,
                format!("spawn failed: {e}"),
                can_open_unjailed_for(StartFailureKind::WorkerCrashed),
            );
            svc.republish();
            return;
        }
    };
    shared.mutable.lock().unwrap().child_pid = child.id();

    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let (write_tx, write_rx) = mpsc::unbounded_channel::<ToWorker>();
    *shared.to_worker.lock().unwrap() = Some(write_tx.clone());
    let writer_handle = tokio::spawn(writer_loop(stdin, write_rx));
    let stderr_handle = tokio::spawn(stderr_loop(stderr, shared.clone(), ps.clone()));

    let init = WorkerInit {
        protocol: PROTOCOL,
        project: shared.id.clone(),
        root: shared.root.clone(),
        jailed,
        hooks: settings.config.hooks.clone(),
        mcp: if jailed {
            Default::default()
        } else {
            settings.config.mcp.clone()
        },
        output_bytes: settings.config.limits.tool_output_bytes as usize,
    };
    let _ = write_tx.send(ToWorker::Init { init });
    drop(write_tx);

    let (reader_tx, mut reader_rx) = mpsc::unbounded_channel();
    let reader_handle = tokio::spawn(reader_task(BufReader::new(stdout), reader_tx));

    let sleep = tokio::time::sleep(limits.start_timeout);
    tokio::pin!(sleep);
    let mut became_ready = false;
    let mut timed_out = false;
    loop {
        tokio::select! {
            ev = reader_rx.recv() => {
                match ev {
                    Some(ReaderEvent::Frame(msg)) => {
                        if matches!(msg, FromWorker::Ready { .. }) {
                            became_ready = true;
                        }
                        handle_from_worker(msg, &shared, &ps).await;
                    }
                    Some(ReaderEvent::Ended) | None => break,
                }
            }
            _ = &mut sleep, if !became_ready => {
                timed_out = true;
                fail(
                    &shared,
                    StartFailureKind::Timeout,
                    "start timed out".into(),
                    can_open_unjailed_for(StartFailureKind::Timeout),
                );
                svc.republish();
                if let Some(pid) = shared.mutable.lock().unwrap().child_pid {
                    launcher::signal(pid, rustix::process::Signal::TERM);
                }
                break;
            }
        }
    }
    let _ = reader_handle.await;

    *shared.to_worker.lock().unwrap() = None;
    let _ = writer_handle.await;
    let _ = stderr_handle.await;

    let status = child.wait().await;
    finish(
        &svc,
        &shared,
        limits,
        status.ok().and_then(|s| s.code()),
        timed_out,
    );
}

async fn handle_from_worker(msg: FromWorker, shared: &Arc<Shared>, ps: &Weak<ProjectService>) {
    match msg {
        FromWorker::Ready { ready } => {
            {
                let mut m = shared.mutable.lock().unwrap();
                m.mcp = ready.mcp.clone();
                m.ready_data = Some(ready);
            }
            shared.state_tx.send_replace(ProjectState::Ready);
            republish(ps);
        }
        FromWorker::Progress { id, progress } => {
            let sender = {
                let pending = shared.pending.lock().unwrap();
                pending.get(&id).and_then(|p| p.progress.clone())
            };
            if let Some(sender) = sender {
                let _ = sender.send(progress).await;
            }
        }
        FromWorker::Response { id, response } => complete(shared, id, Ok(response)),
        FromWorker::Error { id, error } => complete(shared, id, Err(error)),
        FromWorker::ToolsChanged { tools } => {
            if let Some(ready) = shared.mutable.lock().unwrap().ready_data.as_mut() {
                ready.tools = tools;
            }
        }
        FromWorker::Notice { text } => {
            let mut m = shared.mutable.lock().unwrap();
            m.warnings.push(text);
            if m.warnings.len() > 20 {
                m.warnings.remove(0);
            }
            drop(m);
            republish(ps);
        }
    }
}

fn complete(shared: &Arc<Shared>, id: u64, result: Result<WorkerResponse, WorkerError>) {
    if let Some(pending) = shared.pending.lock().unwrap().remove(&id) {
        let _ = pending.tx.send(result);
    }
}

fn republish(ps: &Weak<ProjectService>) {
    if let Some(svc) = ps.upgrade() {
        svc.republish();
    }
}

fn finish(
    svc: &Arc<ProjectService>,
    shared: &Arc<Shared>,
    limits: Limits,
    code: Option<i32>,
    timed_out: bool,
) {
    let was_closing = {
        let mut m = shared.mutable.lock().unwrap();
        let c = m.closing;
        m.closing = false;
        m.child_pid = None;
        c
    };
    if was_closing {
        drain_pending(shared, "project closed");
        shared.state_tx.send_replace(ProjectState::Closed);
        svc.republish();
        return;
    }
    if timed_out {
        drain_pending(shared, "start timed out");
        svc.republish();
        return;
    }
    let kind = map_exit_code(code);
    let now = now_ms();
    let (should_restart, jailed) = {
        let mut m = shared.mutable.lock().unwrap();
        let within_window = m
            .last_auto_restart
            .is_some_and(|t| now.saturating_sub(t) < limits.restart_window.as_millis() as u64);
        let restart = matches!(kind, StartFailureKind::WorkerCrashed) && !within_window;
        if restart {
            m.last_auto_restart = Some(now);
        }
        (restart, m.jailed)
    };
    if should_restart {
        drain_pending(shared, "worker crashed, restarting");
        svc.spawn_start(shared.clone(), jailed);
        return;
    }
    let message = {
        let last = shared.mutable.lock().unwrap().last_stderr_line.clone();
        last.unwrap_or_else(|| format!("worker exited unexpectedly (code {code:?})"))
    };
    drain_pending(shared, &message);
    fail(shared, kind, message, can_open_unjailed_for(kind));
    svc.republish();
}

pub(crate) async fn stop_project(shared: Arc<Shared>, limits: Limits) {
    shared.mutable.lock().unwrap().closing = true;
    if let Some(tx) = shared.to_worker.lock().unwrap().take() {
        let _ = tx.send(ToWorker::Shutdown);
        drop(tx);
    }
    let mut rx = shared.state_tx.subscribe();
    if wait_closed(&mut rx, limits.stop_grace).await {
        return;
    }
    if let Some(pid) = shared.mutable.lock().unwrap().child_pid {
        launcher::signal(pid, rustix::process::Signal::TERM);
    }
    if wait_closed(&mut rx, limits.kill_grace).await {
        return;
    }
    if let Some(pid) = shared.mutable.lock().unwrap().child_pid {
        launcher::signal(pid, rustix::process::Signal::KILL);
    }
    let _ = wait_closed(&mut rx, std::time::Duration::from_secs(5)).await;
}

async fn wait_closed(
    rx: &mut tokio::sync::watch::Receiver<ProjectState>,
    timeout: std::time::Duration,
) -> bool {
    if matches!(*rx.borrow(), ProjectState::Closed) {
        return true;
    }
    tokio::time::timeout(timeout, async {
        loop {
            if rx.changed().await.is_err() {
                return;
            }
            if matches!(*rx.borrow(), ProjectState::Closed) {
                return;
            }
        }
    })
    .await
    .is_ok()
}
