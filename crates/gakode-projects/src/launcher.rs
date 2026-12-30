use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Weak};

use gakode_contracts::{ProjectState, ToWorker};
use gakode_core::write_frame;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin, Command};
use tokio::sync::mpsc;

use crate::service::ProjectService;
use crate::shared::Shared;

pub(crate) fn resolve_worker_path(configured: Option<&PathBuf>) -> io::Result<PathBuf> {
    if let Some(p) = configured {
        return Ok(p.clone());
    }
    let exe = std::env::current_exe()?;
    Ok(exe
        .parent()
        .map(|d| d.join("gakode-worker"))
        .unwrap_or_else(|| PathBuf::from("gakode-worker")))
}

/// IF-02: "A jailed start needs a /nix/store path."
pub(crate) fn is_in_nix_store(path: &Path) -> bool {
    path.starts_with("/nix/store")
}

/// Command line per IF-10: jailed is `<launcher> --root R -- <worker>`, unjailed is `<worker>` alone.
/// Both run with the project root as their current directory, so a tool given a relative
/// path resolves against the project, not the daemon's own directory.
pub(crate) fn build_command(
    launcher: &Path,
    worker: &Path,
    jailed: bool,
    root: &Path,
    env: &BTreeMap<String, String>,
) -> Command {
    let mut cmd = if jailed {
        let mut c = Command::new(launcher);
        c.arg("--root").arg(root).arg("--").arg(worker);
        c
    } else {
        Command::new(worker)
    };
    cmd.current_dir(root);
    cmd.env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    cmd
}

/// Signals only the direct child; the launcher owns cleanup of anything below it (Orphans row).
pub(crate) fn signal(pid: u32, sig: rustix::process::Signal) {
    if let Some(p) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(p, sig);
    }
}

pub(crate) async fn writer_loop(mut stdin: ChildStdin, mut rx: mpsc::UnboundedReceiver<ToWorker>) {
    while let Some(msg) = rx.recv().await {
        if write_frame(&mut stdin, &msg).await.is_err() {
            break;
        }
    }
    let _ = stdin.shutdown().await;
}

pub(crate) async fn stderr_loop(
    stderr: ChildStderr,
    shared: Arc<Shared>,
    ps: Weak<ProjectService>,
) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        {
            let mut m = shared.mutable.lock().unwrap();
            m.last_stderr_line = Some(line.clone());
            if line.to_ascii_lowercase().contains("dev shell") {
                m.warnings.push(line.clone());
                if m.warnings.len() > 20 {
                    m.warnings.remove(0);
                }
            }
        }
        let changed = shared.state_tx.send_if_modified(|state| {
            if let ProjectState::Starting { detail, .. } = state
                && *detail != line
            {
                *detail = line.clone();
                return true;
            }
            false
        });
        if changed && let Some(svc) = ps.upgrade() {
            svc.republish();
        }
    }
}
