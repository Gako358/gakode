mod fs_tools;
mod guard;
mod image;
mod output;
mod search;
mod specs;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gakode_contracts::{ToolCall, ToolDisplay, ToolResult, ToolSpec, ToolStatus};
use serde_json::Value;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use guard::Guard;

pub struct Tools {
    guard: Guard,
    output_bytes: usize,
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

impl Tools {
    pub fn new(root: PathBuf, jailed: bool, output_bytes: usize) -> Self {
        Tools {
            guard: Guard::new(root, jailed),
            output_bytes,
            locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        specs::all()
    }

    pub fn handles(&self, name: &str) -> bool {
        specs::NAMES.contains(&name)
    }

    pub async fn call(
        &self,
        call: &ToolCall,
        confine: bool,
        cancel: CancellationToken,
    ) -> ToolResult {
        if cancel.is_cancelled() {
            return ToolResult {
                status: ToolStatus::Cancelled,
                content: Vec::new(),
                display: None,
            };
        }
        match call.name.as_str() {
            "gakode__read_file" => fs_tools::read_file(
                &self.guard,
                confine,
                &call.args,
                self.output_bytes,
                call.id.as_str(),
            ),
            "gakode__write_file" => {
                self.with_locks(&[self.lock_key(&call.args, "path")], || {
                    fs_tools::write_file(&self.guard, confine, &call.args)
                })
                .await
            }
            "gakode__edit_file" => {
                self.with_locks(&[self.lock_key(&call.args, "path")], || {
                    fs_tools::edit_file(&self.guard, confine, &call.args, true)
                })
                .await
            }
            "gakode__preview_file_change" => {
                fs_tools::edit_file(&self.guard, confine, &call.args, false)
            }
            "gakode__move_file" => {
                self.with_locks(
                    &[
                        self.lock_key(&call.args, "source"),
                        self.lock_key(&call.args, "destination"),
                    ],
                    || fs_tools::move_file(&self.guard, confine, &call.args),
                )
                .await
            }
            "gakode__grep" => {
                search::grep(
                    &self.guard,
                    confine,
                    &call.args,
                    self.output_bytes,
                    call.id.as_str(),
                    &cancel,
                )
                .await
            }
            "gakode__directory_tree" => search::directory_tree(
                &self.guard,
                confine,
                &call.args,
                self.output_bytes,
                call.id.as_str(),
            ),
            "gakode__view_image" => image::view_image(&self.guard, confine, &call.args),
            other => ToolResult::error(format!("unknown tool: {other}")),
        }
    }

    pub async fn preview(&self, call: &ToolCall) -> Option<ToolDisplay> {
        match call.name.as_str() {
            "gakode__write_file" => fs_tools::preview_write(&self.guard, true, &call.args),
            "gakode__edit_file" => fs_tools::preview_edit(&self.guard, true, &call.args),
            _ => None,
        }
    }

    /// The real, symlink-resolved, root-relative location a path argument names, used as the
    /// per-path lock key so that a relative spelling, an absolute one, and one reached through
    /// a symlink all serialize against the very same lock when they name the same file.
    fn lock_key(&self, args: &Value, field: &str) -> Option<PathBuf> {
        let raw = args.get(field).and_then(Value::as_str)?;
        Some(canonical_lock_key(&self.guard, Path::new(raw)))
    }

    /// Serializes concurrent calls that touch the same path(s), so two parallel edits of one
    /// file both land instead of one clobbering the other's read-modify-write.
    async fn with_locks(
        &self,
        paths: &[Option<PathBuf>],
        f: impl FnOnce() -> ToolResult,
    ) -> ToolResult {
        let mut sorted: Vec<PathBuf> = paths.iter().flatten().cloned().collect();
        sorted.sort();
        sorted.dedup();
        let mut guards = Vec::with_capacity(sorted.len());
        for path in &sorted {
            guards.push(self.lock_path(path).await);
        }
        let result = f();
        drop(guards);
        self.release_unused_locks(&sorted).await;
        result
    }

    async fn lock_path(&self, path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let mut map = self.locks.lock().await;
        let entry = map
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        drop(map);
        entry.lock_owned().await
    }

    async fn release_unused_locks(&self, paths: &[PathBuf]) {
        let mut map = self.locks.lock().await;
        for path in paths {
            if map
                .get(path)
                .is_some_and(|entry| Arc::strong_count(entry) == 1)
            {
                map.remove(path);
            }
        }
    }
}

/// Resolves `path` against the root, then canonicalizes as much of it as exists on disk
/// (following any symlink), appending back whatever tail does not exist yet. That makes a
/// relative path, an absolute one, and a path reached through a symlink, all map to the same
/// key when they name the same file.
fn canonical_lock_key(guard: &Guard, path: &Path) -> PathBuf {
    let absolute = guard.resolve(path);
    let mut existing: &Path = &absolute;
    let mut tail: Vec<&OsStr> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            let mut result = real;
            for comp in tail.iter().rev() {
                result.push(comp);
            }
            return result;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                existing = parent;
            }
            _ => return absolute,
        }
    }
}
