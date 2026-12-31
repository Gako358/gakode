use std::sync::{Arc, Weak};
use std::time::Duration;

use gakode_contracts::{
    FromWorker, PROTOCOL, ProjectState, StartFailure, StartFailureKind, ToWorker, WorkerError,
    WorkerInit, WorkerResponse,
};
use gakode_core::read_frame;
use tokio::io::BufReader;
use tokio::process::ChildStdout;
use tokio::sync::{mpsc, watch};

use crate::launcher::{
    self, build_command, is_in_nix_store, resolve_worker_path, stderr_loop, writer_loop,
};
use crate::limits::Limits;
use crate::service::ProjectService;
use crate::shared::{Mutable, Pending, Shared, now_ms};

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

/// Bumps the generation, sets `jailed`, marks the run active, resets
/// closing/close_timed_out/`pending_restart`/escalation, clears stale
/// background owners, and publishes `Starting` - all while `m` is still
/// locked, so no other claimant can see a window between the mutation and
/// the publish. Does not touch `last_auto_restart`; callers decide whether
/// to preserve or reset it.
fn claim_generation_locked(shared: &Arc<Shared>, m: &mut Mutable, jailed: bool) -> u64 {
    m.generation += 1;
    m.jailed = jailed;
    m.run_active = true;
    m.closing = false;
    m.close_timed_out = false;
    m.pending_restart = None;
    m.escalation_stage = 0;
    m.background_owners.clear();
    let generation = m.generation;
    shared.state_tx.send_replace(ProjectState::Starting {
        since: now_ms(),
        detail: "launching".into(),
    });
    generation
}

/// Atomically claims a start: only succeeds while nothing is alive
/// (`!run_active`), whatever the published state says. Losers get `None`
/// and just wait for readiness instead of racing a spawn.
pub(crate) fn claim_start(shared: &Arc<Shared>, jailed: bool) -> Option<u64> {
    let mut m = shared.mutable.lock().unwrap();
    if m.run_active || m.removed {
        return None;
    }
    m.last_auto_restart = None;
    Some(claim_generation_locked(shared, &mut m, jailed))
}

/// Why a run ended, for `end_run` to turn into the right next state when
/// the run wasn't closing.
enum RunOutcome {
    Failed {
        kind: StartFailureKind,
        message: String,
    },
    Exited {
        code: Option<i32>,
    },
}

/// What the caller of `end_run` must do once the lock is released.
enum AfterEnd {
    /// The generation that ended was already superseded; nothing to do.
    Stale,
    Settled,
    Respawn(u64, bool),
}

/// The only place a run ends: no flake, bad config, spawn failure, close
/// before spawn, a start timeout, a crash or a normal exit all funnel
/// through here. Under one `mutable` lock: checks the generation; clears
/// `child_pid`, `to_worker`, `run_active`, `closing`, `close_timed_out` and
/// `escalation_stage`; fails the pending calls of that generation; decides
/// the next state; and publishes it before the lock is released. Only
/// republishing the summary and spawning a claimed generation happen after
/// the lock (the caller does that from the returned `AfterEnd`).
fn end_run(shared: &Arc<Shared>, limits: Limits, generation: u64, outcome: RunOutcome) -> AfterEnd {
    let mut m = shared.mutable.lock().unwrap();
    if m.generation != generation {
        return AfterEnd::Stale;
    }
    let was_closing = m.closing;
    m.child_pid = None;
    *shared.to_worker.lock().unwrap() = None;
    m.run_active = false;
    m.closing = false;
    m.close_timed_out = false;
    m.escalation_stage = 0;

    if was_closing {
        drain_pending(shared, "project closed");
        if let Some(jailed) = m.pending_restart.take() {
            m.last_auto_restart = None;
            let new_generation = claim_generation_locked(shared, &mut m, jailed);
            return AfterEnd::Respawn(new_generation, jailed);
        }
        m.ready_data = None;
        m.last_closed_generation = generation;
        shared.state_tx.send_replace(ProjectState::Closed);
        return AfterEnd::Settled;
    }

    match outcome {
        RunOutcome::Failed { kind, message } => {
            drain_pending(shared, &message);
            fail(shared, kind, message, can_open_unjailed_for(kind));
            AfterEnd::Settled
        }
        RunOutcome::Exited { code } => {
            let kind = map_exit_code(code);
            let now = now_ms();
            let within_window = m
                .last_auto_restart
                .is_some_and(|t| now.saturating_sub(t) < limits.restart_window.as_millis() as u64);
            if matches!(kind, StartFailureKind::WorkerCrashed) && !within_window {
                drain_pending(shared, "worker crashed, restarting");
                let jailed = m.jailed;
                m.last_auto_restart = Some(now);
                let new_generation = claim_generation_locked(shared, &mut m, jailed);
                return AfterEnd::Respawn(new_generation, jailed);
            }
            let message = m
                .last_stderr_line
                .clone()
                .unwrap_or_else(|| format!("worker exited unexpectedly (code {code:?})"));
            drain_pending(shared, &message);
            fail(shared, kind, message, can_open_unjailed_for(kind));
            AfterEnd::Settled
        }
    }
}

/// Republishes and, if `end_run` claimed a next generation, spawns it -
/// both only after the lock `end_run` held is released.
fn settle(
    svc: &Arc<ProjectService>,
    shared: &Arc<Shared>,
    limits: Limits,
    generation: u64,
    outcome: RunOutcome,
) {
    match end_run(shared, limits, generation, outcome) {
        AfterEnd::Stale => {}
        AfterEnd::Settled => svc.republish(),
        AfterEnd::Respawn(new_generation, jailed) => {
            svc.republish();
            let ps = Arc::downgrade(svc);
            tokio::spawn(run_worker(
                ps,
                shared.clone(),
                limits,
                jailed,
                new_generation,
            ));
        }
    }
}

/// Writes `pid` under the lock, only if `generation` is still current.
fn set_current_child_pid(shared: &Arc<Shared>, generation: u64, pid: Option<u32>) {
    let mut m = shared.mutable.lock().unwrap();
    if m.generation == generation {
        m.child_pid = pid;
    }
}

/// Swaps the sender under the lock, only if `generation` is still current.
fn set_current_to_worker(
    shared: &Arc<Shared>,
    generation: u64,
    sender: Option<mpsc::UnboundedSender<ToWorker>>,
) {
    let m = shared.mutable.lock().unwrap();
    if m.generation == generation {
        *shared.to_worker.lock().unwrap() = sender;
    }
}

fn push_warning(shared: &Arc<Shared>, text: &str) {
    let mut m = shared.mutable.lock().unwrap();
    m.warnings.push(text.to_string());
    if m.warnings.len() > 20 {
        m.warnings.remove(0);
    }
}

pub(crate) async fn run_worker(
    ps: Weak<ProjectService>,
    shared: Arc<Shared>,
    limits: Limits,
    jailed: bool,
    generation: u64,
) {
    let Some(svc) = ps.upgrade() else { return };
    shared.mutable.lock().unwrap().last_stderr_line = None;

    if jailed && !shared.root.join("flake.nix").exists() {
        settle(
            &svc,
            &shared,
            limits,
            generation,
            RunOutcome::Failed {
                kind: StartFailureKind::NoFlake,
                message: format!("{} has no flake.nix", shared.root.display()),
            },
        );
        return;
    }

    let settings = svc.settings_snapshot();
    let env = svc.client_env_snapshot();
    let worker_path = match resolve_worker_path(settings.config.worker.as_ref()) {
        Ok(p) => p,
        Err(e) => {
            settle(
                &svc,
                &shared,
                limits,
                generation,
                RunOutcome::Failed {
                    kind: StartFailureKind::BadConfig,
                    message: format!("no worker binary: {e}"),
                },
            );
            return;
        }
    };
    if jailed && limits.require_nix_store && !is_in_nix_store(&worker_path) {
        settle(
            &svc,
            &shared,
            limits,
            generation,
            RunOutcome::Failed {
                kind: StartFailureKind::BadConfig,
                message: format!(
                    "jailed start needs a worker binary in /nix/store, got {}",
                    worker_path.display()
                ),
            },
        );
        return;
    }

    #[cfg(test)]
    if let Some(hook) = shared.start_hook.lock().unwrap().take() {
        hook();
    }
    // A close can land after this generation was claimed but before any
    // child exists: end as closed (or respawn a pending restart) without
    // ever spawning.
    if shared.mutable.lock().unwrap().closing {
        settle(
            &svc,
            &shared,
            limits,
            generation,
            RunOutcome::Exited { code: None },
        );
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
            settle(
                &svc,
                &shared,
                limits,
                generation,
                RunOutcome::Failed {
                    kind: StartFailureKind::WorkerCrashed,
                    message: format!("spawn failed: {e}"),
                },
            );
            return;
        }
    };
    set_current_child_pid(&shared, generation, child.id());

    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let (write_tx, write_rx) = mpsc::unbounded_channel::<ToWorker>();
    set_current_to_worker(&shared, generation, Some(write_tx.clone()));
    let writer_handle = tokio::spawn(writer_loop(stdin, write_rx));
    let mut stderr_handle = tokio::spawn(stderr_loop(stderr, shared.clone(), ps.clone()));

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
    // The pid is now known, so a close that landed just before it was set
    // (and so couldn't signal) still gets the wire shutdown promptly,
    // ahead of the signal-based escalation.
    if shared.mutable.lock().unwrap().closing {
        let _ = write_tx.send(ToWorker::Shutdown);
    }
    drop(write_tx);

    let (reader_tx, mut reader_rx) = mpsc::unbounded_channel();
    let reader_handle = tokio::spawn(reader_task(BufReader::new(stdout), reader_tx));

    let sleep = tokio::time::sleep(limits.start_timeout);
    tokio::pin!(sleep);
    let stop_sleep = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(stop_sleep);
    let mut became_ready = false;
    let mut reader_done = false;
    let mut stopping = false;
    // 0 = idle; 1 = waiting the initial grace (reader-ended only; the
    // start timeout's own grace already elapsed before it signals); 2 =
    // TERM sent, waiting kill_grace; 3 = KILL sent, waiting 5s; 4 = gave up.
    let mut stop_stage: u8 = 0;
    let mut timed_out = false;

    let exit_status = loop {
        tokio::select! {
            status = child.wait() => break status.ok(),
            ev = reader_rx.recv(), if !reader_done => {
                match ev {
                    Some(ReaderEvent::Frame(msg)) => {
                        if !stopping {
                            if matches!(msg, FromWorker::Ready { .. }) {
                                became_ready = true;
                            }
                            handle_from_worker(msg, &shared, &ps, generation).await;
                        }
                    }
                    Some(ReaderEvent::Ended) | None => {
                        reader_done = true;
                        set_current_to_worker(&shared, generation, None);
                        if !stopping && !shared.mutable.lock().unwrap().closing {
                            stopping = true;
                            stop_stage = 1;
                            shared.state_tx.send_replace(ProjectState::Starting {
                                since: now_ms(),
                                detail: "worker protocol ended, stopping".into(),
                            });
                            svc.republish();
                            stop_sleep.as_mut().reset(tokio::time::Instant::now() + limits.stop_grace);
                        }
                    }
                }
            }
            _ = &mut sleep, if !became_ready && !stopping => {
                timed_out = true;
                stopping = true;
                shared.state_tx.send_replace(ProjectState::Starting {
                    since: now_ms(),
                    detail: "start timed out, stopping".into(),
                });
                svc.republish();
                if claim_escalation_stage(&shared, generation, 1) {
                    signal_if_current(&shared, generation, rustix::process::Signal::TERM);
                }
                stop_stage = 2;
                stop_sleep.as_mut().reset(tokio::time::Instant::now() + limits.kill_grace);
            }
            _ = &mut stop_sleep, if stopping && stop_stage < 4 => {
                match stop_stage {
                    1 => {
                        if claim_escalation_stage(&shared, generation, 1) {
                            signal_if_current(&shared, generation, rustix::process::Signal::TERM);
                        }
                        stop_stage = 2;
                        stop_sleep.as_mut().reset(tokio::time::Instant::now() + limits.kill_grace);
                    }
                    2 => {
                        if claim_escalation_stage(&shared, generation, 2) {
                            signal_if_current(&shared, generation, rustix::process::Signal::KILL);
                        }
                        stop_stage = 3;
                        stop_sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(5));
                    }
                    _ => {
                        tracing::error!(project = %shared.id, "worker did not exit after TERM/KILL");
                        {
                            let mut m = shared.mutable.lock().unwrap();
                            m.close_timed_out = true;
                        }
                        push_warning(&shared, "closing timed out; the worker may still be running");
                        shared.state_tx.send_modify(|_| {});
                        svc.republish();
                        stop_stage = 4;
                    }
                }
            }
        }
    };

    // Clear the pid at once: a reused pid must never be signalled again.
    set_current_child_pid(&shared, generation, None);

    // A descendant holding stdout or stderr open must not delay this: give
    // stdout and stderr one shared deadline to drain whatever is already in
    // flight, then abort whichever of the two is still running at it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let _ = tokio::time::timeout_at(deadline, async {
        while let Some(ReaderEvent::Frame(msg)) = reader_rx.recv().await {
            handle_from_worker(msg, &shared, &ps, generation).await;
        }
    })
    .await;
    reader_handle.abort();
    writer_handle.abort();
    let _ = tokio::time::timeout_at(deadline, &mut stderr_handle).await;
    stderr_handle.abort();

    let outcome = if timed_out {
        RunOutcome::Failed {
            kind: StartFailureKind::Timeout,
            message: "start timed out".into(),
        }
    } else {
        RunOutcome::Exited {
            code: exit_status.and_then(|s| s.code()),
        }
    };
    settle(&svc, &shared, limits, generation, outcome);
}

async fn handle_from_worker(
    msg: FromWorker,
    shared: &Arc<Shared>,
    ps: &Weak<ProjectService>,
    generation: u64,
) {
    match msg {
        FromWorker::Ready { ready } => {
            {
                let mut m = shared.mutable.lock().unwrap();
                if m.generation != generation || m.closing {
                    return;
                }
                m.mcp = ready.mcp.clone();
                m.ready_data = Some(ready);
                m.epoch += 1;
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
            let mut m = shared.mutable.lock().unwrap();
            if m.generation != generation || m.closing {
                return;
            }
            if let Some(ready) = m.ready_data.as_mut() {
                ready.tools = tools;
            }
        }
        FromWorker::Notice { text } => {
            let mut m = shared.mutable.lock().unwrap();
            if m.generation != generation || m.closing {
                return;
            }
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

/// What a caller of `begin_close` wants: stop the project, or restart it
/// (keeping or changing jail mode).
pub(crate) enum CloseIntent {
    Stop,
    Restart(bool),
}

/// What `begin_close` resolved to.
pub(crate) enum CloseOutcome {
    /// `Stop` on an already-ended generation: `Closed` is published, done.
    Resolved,
    /// `Restart` on an already-ended generation: the next generation is
    /// claimed (published `Starting`) and must be spawned by the caller.
    Claimed(u64, bool),
    /// A generation is alive and now closing; await its end.
    InProgress(u64),
}

/// Records the intent under one `mutable` lock. If nothing is alive
/// (`!run_active`): `Stop` publishes `Closed` and clears the flags;
/// `Restart` claims a generation at once (covers restarting from `Failed`
/// or `Closed`). If a generation is alive: marks it closing; `Stop` clears
/// `pending_restart`, `Restart` sets it - whichever request lands last
/// wins once the run ends. The `to_worker` sender (if any) is taken and
/// sent `Shutdown` so the wire message beats the escalation's own grace
/// wait.
fn begin_close(shared: &Arc<Shared>, intent: CloseIntent) -> CloseOutcome {
    let mut m = shared.mutable.lock().unwrap();
    if !m.run_active {
        return match intent {
            CloseIntent::Stop => {
                m.closing = false;
                m.close_timed_out = false;
                shared.state_tx.send_replace(ProjectState::Closed);
                CloseOutcome::Resolved
            }
            CloseIntent::Restart(jailed) => {
                if m.removed {
                    return CloseOutcome::Resolved;
                }
                m.last_auto_restart = None;
                let generation = claim_generation_locked(shared, &mut m, jailed);
                CloseOutcome::Claimed(generation, jailed)
            }
        };
    }
    m.closing = true;
    match intent {
        CloseIntent::Stop => m.pending_restart = None,
        CloseIntent::Restart(jailed) => m.pending_restart = Some(jailed),
    }
    let generation = m.generation;
    let sender = shared.to_worker.lock().unwrap().take();
    drop(m);
    if let Some(tx) = sender {
        let _ = tx.send(ToWorker::Shutdown);
    }
    CloseOutcome::InProgress(generation)
}

pub(crate) async fn stop_project(
    ps: Weak<ProjectService>,
    shared: Arc<Shared>,
    limits: Limits,
) -> bool {
    match begin_close(&shared, CloseIntent::Stop) {
        CloseOutcome::Resolved => true,
        CloseOutcome::InProgress(generation) => {
            let ended = escalate_until_closed(ps, shared.clone(), limits, generation).await;
            ended && confirmed_stop(&shared, generation)
        }
        CloseOutcome::Claimed(..) => unreachable!("Stop never claims a generation"),
    }
}

pub(crate) fn begin_restart(shared: &Arc<Shared>, jailed: bool) -> CloseOutcome {
    begin_close(shared, CloseIntent::Restart(jailed))
}

/// Runs `f` with `mutable` locked, but only if `generation` still
/// identifies the live run; a replacement generation is never touched.
fn with_current_generation<R>(
    shared: &Arc<Shared>,
    generation: u64,
    f: impl FnOnce(&mut Mutable) -> R,
) -> Option<R> {
    let mut m = shared.mutable.lock().unwrap();
    if m.generation == generation {
        Some(f(&mut m))
    } else {
        None
    }
}

fn signal_if_current(shared: &Arc<Shared>, generation: u64, sig: rustix::process::Signal) {
    with_current_generation(shared, generation, |m| {
        if let Some(pid) = m.child_pid {
            launcher::signal(pid, sig);
        }
    });
}

/// Several waiters can race to end the same run (another closer, or the
/// run's own start-timeout escalation); only the first to reach `stage`
/// actually signals.
fn claim_escalation_stage(shared: &Arc<Shared>, generation: u64, stage: u8) -> bool {
    with_current_generation(shared, generation, |m| {
        if m.escalation_stage < stage {
            m.escalation_stage = stage;
            true
        } else {
            false
        }
    })
    .unwrap_or(false)
}

/// A stop is only confirmed if this generation actually reached `Closed`;
/// one that moved on through a restart did not.
fn confirmed_stop(shared: &Arc<Shared>, generation: u64) -> bool {
    shared.mutable.lock().unwrap().last_closed_generation >= generation
}

/// Waits for the run to end, escalating grace -> TERM -> grace -> KILL ->
/// grace, reading the live pid under one lock immediately before every
/// signal so `end_run` cannot clear it in between. Returns whether the run
/// ended at all within that budget - whatever it ended as (`Closed`, or a
/// respawn through a pending restart); callers that need to know whether
/// their own stop was the one that stuck check `confirmed_stop` too. If
/// the child never exits, returns `false` and, only while this is still
/// the live close, marks it timed out and republishes a warning (`closing`
/// is left as-is: a later exit still resolves normally).
pub(crate) async fn escalate_until_closed(
    ps: Weak<ProjectService>,
    shared: Arc<Shared>,
    limits: Limits,
    generation: u64,
) -> bool {
    let mut rx = shared.state_tx.subscribe();
    if wait_ended(&mut rx, &shared, generation, limits.stop_grace).await {
        return true;
    }
    if claim_escalation_stage(&shared, generation, 1) {
        signal_if_current(&shared, generation, rustix::process::Signal::TERM);
    }
    if wait_ended(&mut rx, &shared, generation, limits.kill_grace).await {
        return true;
    }
    if claim_escalation_stage(&shared, generation, 2) {
        signal_if_current(&shared, generation, rustix::process::Signal::KILL);
    }
    if wait_ended(&mut rx, &shared, generation, Duration::from_secs(5)).await {
        return true;
    }
    #[cfg(test)]
    if let Some(hook) = shared.timeout_mark_hook.lock().unwrap().take() {
        hook();
    }
    let timed_out = with_current_generation(&shared, generation, |m| {
        if m.run_active && m.closing {
            m.close_timed_out = true;
            true
        } else {
            false
        }
    });
    if timed_out != Some(true) {
        return true;
    }
    tracing::error!(project = %shared.id, "worker did not exit after TERM/KILL; closing timed out");
    push_warning(
        &shared,
        "closing timed out; the worker may still be running",
    );
    if let Some(svc) = ps.upgrade() {
        svc.republish();
    }
    // state_tx never changes while a close is stuck (it stays Ready), so
    // force a wakeup for anyone waiting on it to notice `close_timed_out`,
    // without risking overwriting a concurrent legitimate transition.
    shared.state_tx.send_modify(|_| {});
    false
}

fn generation_ended(
    shared: &Arc<Shared>,
    rx: &watch::Receiver<ProjectState>,
    generation: u64,
) -> bool {
    matches!(
        *rx.borrow(),
        ProjectState::Closed | ProjectState::Failed { .. }
    ) || shared.mutable.lock().unwrap().generation != generation
}

async fn wait_ended(
    rx: &mut watch::Receiver<ProjectState>,
    shared: &Arc<Shared>,
    generation: u64,
    timeout: Duration,
) -> bool {
    if generation_ended(shared, rx, generation) {
        return true;
    }
    tokio::time::timeout(timeout, async {
        loop {
            if rx.changed().await.is_err() {
                return;
            }
            if generation_ended(shared, rx, generation) {
                return;
            }
        }
    })
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_core::ProjectId;
    use std::path::PathBuf;

    #[test]
    fn a_stale_end_run_does_not_disturb_a_replacement() {
        let root = PathBuf::from("/tmp/gakode-projects-supervisor-unit-root");
        let shared = Shared::new(
            ProjectId::from_root(&root),
            root,
            "p".into(),
            "default".into(),
            0,
        );
        {
            let mut m = shared.mutable.lock().unwrap();
            m.generation = 2;
            m.run_active = true;
            m.closing = true;
            m.child_pid = Some(4242);
        }
        shared.state_tx.send_replace(ProjectState::Ready);

        let after = end_run(
            &shared,
            Limits::default(),
            1,
            RunOutcome::Exited { code: Some(0) },
        );
        assert!(matches!(after, AfterEnd::Stale));

        let m = shared.mutable.lock().unwrap();
        assert_eq!(m.generation, 2);
        assert!(
            m.run_active,
            "a stale end_run must not clear the replacement's run_active flag"
        );
        assert!(
            m.closing,
            "a stale end_run must not clear the replacement's closing flag"
        );
        assert_eq!(m.child_pid, Some(4242));
        drop(m);
        assert!(
            matches!(*shared.state_tx.borrow(), ProjectState::Ready),
            "a stale end_run must not publish anything for a replacement"
        );
    }

    #[tokio::test]
    async fn a_child_exit_between_the_last_wait_and_the_timeout_mark_leaves_it_unset() {
        let root = PathBuf::from("/tmp/gakode-projects-supervisor-unit-race-root");
        let shared = Shared::new(
            ProjectId::from_root(&root),
            root,
            "p".into(),
            "default".into(),
            0,
        );
        {
            let mut m = shared.mutable.lock().unwrap();
            m.generation = 1;
            m.run_active = true;
            m.closing = true;
        }
        // Left non-terminal on purpose: nothing here should make
        // `wait_ended` itself detect the end early via state_tx, since
        // what is under test is the mark's own check of current
        // `run_active`/`closing` right before it sets the flag.
        shared.state_tx.send_replace(ProjectState::Ready);

        let hook_shared = shared.clone();
        *shared.timeout_mark_hook.lock().unwrap() = Some(Box::new(move || {
            // Simulates `end_run` clearing these for a child that exited
            // right as the escalation's last wait concluded, before the
            // timeout mark itself could run.
            let mut m = hook_shared.mutable.lock().unwrap();
            m.run_active = false;
            m.closing = false;
        }));

        let limits = Limits {
            stop_grace: Duration::from_millis(1),
            kill_grace: Duration::from_millis(1),
            ..Limits::default()
        };
        let ended = escalate_until_closed(Weak::new(), shared.clone(), limits, 1).await;

        assert!(ended);
        assert!(!shared.mutable.lock().unwrap().close_timed_out);
    }
}
