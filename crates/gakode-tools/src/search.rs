use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::process::Stdio;

use gakode_contracts::{ToolResult, ToolStatus};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::guard::Guard;
use crate::output;

#[derive(Deserialize)]
struct GrepArgs {
    path: String,
    pattern: String,
    #[serde(default)]
    include: Option<String>,
    #[serde(default = "default_max_results")]
    max_results: usize,
    #[serde(default = "default_mode")]
    output_mode: String,
}
fn default_max_results() -> usize {
    1000
}
fn default_mode() -> String {
    "files_with_matches".to_string()
}

#[derive(Deserialize)]
struct TreeArgs {
    path: String,
    #[serde(default = "default_depth")]
    max_depth: usize,
}
fn default_depth() -> usize {
    10
}

/// Confines `path` (when `confine`, resolving a relative one against the root either way) and
/// returns a trusted path string to operate on. The returned fd must stay alive for as long as
/// the string is used: `/proc/<pid>/fd/<n>` always refers to the inode the fd was opened on,
/// never to whatever a later path lookup of the original string would now find. `want_dir`
/// forces a directory (`directory_tree`); `grep`'s `path` may name a single file instead.
fn confined_target(
    guard: &Guard,
    confine: bool,
    path: &Path,
    want_dir: bool,
) -> Result<(String, Option<OwnedFd>), String> {
    if !confine {
        return Ok((guard.resolve(path).to_string_lossy().into_owned(), None));
    }
    let fd = if want_dir {
        guard.open_dir(path)
    } else {
        guard.open_any(path)
    }
    .map_err(|e| e.to_string())?;
    let proc_path = format!("/proc/{}/fd/{}", std::process::id(), fd.as_raw_fd());
    Ok((proc_path, Some(fd)))
}

pub async fn grep(
    guard: &Guard,
    confine: bool,
    args: &Value,
    output_bytes: usize,
    call_id: &str,
    cancel: &CancellationToken,
) -> ToolResult {
    let a: GrepArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let (target, _keep_open) = match confined_target(guard, confine, Path::new(&a.path), false) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(e),
    };
    let mut cmd = Command::new("rg");
    // Killed (not merely abandoned) on cancellation: dropping the Child this spawns sends it
    // SIGKILL, so a cancelled call never leaves `rg` running.
    cmd.kill_on_drop(true);
    cmd.arg("--color=never").arg(&a.pattern);
    match a.output_mode.as_str() {
        "files_with_matches" => {
            cmd.arg("--files-with-matches");
        }
        "count" => {
            cmd.arg("--count");
        }
        "content" => {
            cmd.arg("--line-number").arg("--with-filename");
        }
        other => return ToolResult::error(format!("unknown output_mode: {other}")),
    }
    if let Some(include) = &a.include {
        cmd.arg("--glob").arg(include);
    }
    cmd.arg(&target)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::select! {
        res = cmd.output() => match res {
            Ok(o) => o,
            Err(e) => return ToolResult::error(format!("rg: {e}")),
        },
        _ = cancel.cancelled() => return ToolResult { status: ToolStatus::Cancelled, content: Vec::new(), display: None },
    };
    // rg exits 1 for "no matches", which is not a failure.
    if !output.status.success() && output.status.code() != Some(1) {
        return ToolResult::error(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.truncate(a.max_results);
    ToolResult::text(output::limit_output(
        lines.join("\n"),
        output_bytes,
        call_id,
    ))
}

pub fn directory_tree(
    guard: &Guard,
    confine: bool,
    args: &Value,
    output_bytes: usize,
    call_id: &str,
) -> ToolResult {
    let a: TreeArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let (root_str, _keep_open) = match confined_target(guard, confine, Path::new(&a.path), true) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(e),
    };
    let mut lines = Vec::new();
    walk(Path::new(&root_str), &a.path, 0, a.max_depth, &mut lines);
    ToolResult::text(output::limit_output(
        lines.join("\n"),
        output_bytes,
        call_id,
    ))
}

fn walk(dir: &Path, label: &str, depth: usize, max_depth: usize, out: &mut Vec<String>) {
    out.push(format!("{}{}", "  ".repeat(depth), label));
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    names.sort_by_key(|e| e.file_name());
    for entry in names {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if file_type.is_dir() {
            walk(&entry.path(), &name, depth + 1, max_depth, out);
        } else {
            out.push(format!("{}{}", "  ".repeat(depth + 1), name));
        }
    }
}
