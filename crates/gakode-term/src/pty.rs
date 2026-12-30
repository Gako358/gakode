//! Allocates a PTY and spawns the shell, editor or command for a terminal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gakode_contracts::{ServiceError, TermKind};
use pty_process::{Command, Pty, Size};
use tokio::process::Child;

pub struct Spawned {
    pub pty: Pty,
    pub child: Child,
}

pub fn spawn(
    kind: &TermKind,
    cwd: &Path,
    cols: u16,
    rows: u16,
    env: &BTreeMap<String, String>,
) -> Result<Spawned, ServiceError> {
    if !cwd.is_dir() {
        return Err(ServiceError::Invalid {
            message: format!("working directory does not exist: {}", cwd.display()),
        });
    }
    let (pty, pts) = pty_process::open().map_err(err)?;
    pty.resize(Size::new(rows, cols)).map_err(err)?;
    let (program, args) = program_for(kind, env)?;
    let mut cmd = Command::new(program).args(args).current_dir(cwd);
    // The client's environment comes first; TERM and COLORTERM always win
    // on top of it, regardless of what the client sent for those two.
    for (key, value) in env {
        cmd = cmd.env(key, value);
    }
    cmd = cmd
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor");
    let child = cmd.spawn(pts).map_err(err)?;
    Ok(Spawned { pty, child })
}

/// Sends `sig` to the whole process group of `pid` (every PTY child is made
/// a session leader by `pty_process`, so its pid is already its own process
/// group id). A program that traps or ignores `SIGHUP` is still reached,
/// since this never relies on the PTY's natural hangup signal.
pub fn signal_group(pid: u32, sig: rustix::process::Signal) {
    let Ok(raw) = i32::try_from(pid) else {
        return;
    };
    if let Some(p) = rustix::process::Pid::from_raw(raw) {
        let _ = rustix::process::kill_process_group(p, sig);
    }
}

fn program_for(
    kind: &TermKind,
    env: &BTreeMap<String, String>,
) -> Result<(String, Vec<String>), ServiceError> {
    match kind {
        TermKind::Shell => {
            let shell = lookup(env, "SHELL").unwrap_or_else(|| "/bin/sh".to_string());
            Ok((shell, Vec::new()))
        }
        TermKind::Command { argv } => {
            let mut it = argv.iter();
            let program = it.next().cloned().ok_or_else(|| ServiceError::Invalid {
                message: "empty command".to_string(),
            })?;
            Ok((program, it.cloned().collect()))
        }
        TermKind::Editor { path, line } => {
            let nvim = find_neovim(env)?;
            let mut args = Vec::new();
            if let Some(line) = line {
                args.push(format!("+{line}"));
            }
            if let Some(path) = path {
                args.push(path.to_string_lossy().into_owned());
            }
            Ok((nvim, args))
        }
    }
}

/// `$EDITOR`/`$PATH`/`$SHELL` are resolved from the client's own environment
/// (the `env` parameter), falling back to this process's environment, which
/// is what the spawned child would inherit anyway for anything the client
/// did not override.
fn lookup(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

fn find_neovim(env: &BTreeMap<String, String>) -> Result<String, ServiceError> {
    if let Some(editor) = lookup(env, "EDITOR")
        && is_neovim(&editor)
    {
        return Ok(editor);
    }
    if which(env, "nvim").is_some() {
        return Ok("nvim".to_string());
    }
    Err(ServiceError::Invalid {
        message: "Neovim not found: set $EDITOR or install nvim".to_string(),
    })
}

fn is_neovim(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n == "nvim")
        .unwrap_or(false)
}

fn which(env: &BTreeMap<String, String>, program: &str) -> Option<PathBuf> {
    let paths = lookup(env, "PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

fn err(e: pty_process::Error) -> ServiceError {
    ServiceError::Failed {
        message: e.to_string(),
    }
}
