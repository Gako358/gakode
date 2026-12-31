use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gakode_contracts::testing::test_settings;
use gakode_contracts::{FromWorker, McpStatus, SettingsHandle, WorkerReady, WorkerResponse};
use serde_json::json;

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base =
            std::env::temp_dir().join(format!("gakode-projects-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        Self(base)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

/// Builds the exact wire bytes gakode-projects expects to read, using the real
/// contracts types so the test never has to guess at serde's JSON shape.
pub fn ready_frame_file(dir: &Path, name: &str) -> PathBuf {
    let ready = FromWorker::Ready {
        ready: WorkerReady {
            protocol: 1,
            tools: Vec::new(),
            mcp: vec![McpStatus {
                name: "nix".into(),
                ok: true,
                message: None,
            }],
            agents_md: Vec::new(),
        },
    };
    let json = serde_json::to_vec(&ready).unwrap();
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&(json.len() as u32).to_be_bytes());
    buf.extend_from_slice(&json);
    let path = dir.join(name);
    std::fs::write(&path, buf).unwrap();
    path
}

pub fn settings_for(worker: &Path, launcher: &Path, jail_enable: bool) -> Arc<SettingsHandle> {
    test_settings(
        json!({ "worker": worker, "jail": { "enable": jail_enable, "launcher": launcher } }),
        Vec::new(),
    )
}

pub fn project_root(dir: &Path, with_flake: bool) -> PathBuf {
    let root = dir.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    if with_flake {
        std::fs::write(root.join("flake.nix"), "{}").unwrap();
    }
    root
}

/// A real client's Hello always includes PATH (IF-13's allowlist); the fake launcher
/// scripts need it to find `cat`, `sleep`, `wc`, etc.
pub fn env_with(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Ok(path) = std::env::var("PATH") {
        env.insert("PATH".to_string(), path);
    }
    for (k, v) in extra {
        env.insert((*k).to_string(), (*v).to_string());
    }
    env
}

pub fn test_paths(dir: &Path) -> gakode_core::Paths {
    let paths = gakode_core::Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.join("state"),
        runtime_dir: dir.join("runtime"),
    };
    paths.ensure().unwrap();
    paths
}

/// Polls a file until it has content or a deadline passes, for assertions on
/// a background process's side effects (e.g. a script writing `pwd`).
pub async fn wait_for_file(path: &Path, timeout: std::time::Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && !s.is_empty()
        {
            return s;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {}", path.display());
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Polls for a path's mere existence (a marker touched by a fake worker
/// script), as a real synchronization barrier instead of a blind sleep.
pub async fn wait_for_marker(path: &Path, timeout: std::time::Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if path.exists() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for marker {}", path.display());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The exact wire bytes for one `FromWorker::Response`, length-prefixed.
pub fn response_frame_bytes(id: u64, response: WorkerResponse) -> Vec<u8> {
    let message = FromWorker::Response { id, response };
    let json = serde_json::to_vec(&message).unwrap();
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&(json.len() as u32).to_be_bytes());
    buf.extend_from_slice(&json);
    buf
}

/// Writes the response a [`responsive_worker_script`] should send back for
/// the `n`th (1-based) request frame it reads, matching `call_id` 1:1 since
/// a fresh project's first `worker()` admission is always call id 1.
pub fn write_numbered_response(dir: &Path, n: u64, response: WorkerResponse) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(n.to_string());
    std::fs::write(&path, response_frame_bytes(n, response)).unwrap();
    path
}

/// A fake worker that emits `$READY_FRAME`, then reads length-prefixed
/// frames from stdin. For each one that is a `Request`, it touches
/// `$REQUEST_SEEN_DIR/<n>` (1-based, in arrival order) as soon as the whole
/// frame has been read -- a real synchronization barrier proving gakode-projects
/// already registered that call as pending/in-flight before admitting the
/// next one -- then, only if `$RESPONSES_DIR/<n>` exists, answers with its
/// bytes. A request with no matching response file is deliberately left
/// unanswered (simulating a call that never completes).
pub fn responsive_worker_script() -> &'static str {
    "#!/bin/sh\n\
cat \"$READY_FRAME\"\n\
n=0\n\
while :; do\n\
  hdr=\"$(mktemp)\"\n\
  dd bs=1 count=4 of=\"$hdr\" status=none 2>/dev/null\n\
  hdr_bytes=$(wc -c < \"$hdr\")\n\
  if [ \"$hdr_bytes\" -lt 4 ]; then\n\
    rm -f \"$hdr\"\n\
    exit 0\n\
  fi\n\
  set -- $(od -An -N4 -t u1 \"$hdr\")\n\
  len=$((($1 << 24) + ($2 << 16) + ($3 << 8) + $4))\n\
  rm -f \"$hdr\"\n\
  payload=\"$(mktemp)\"\n\
  dd bs=1 count=\"$len\" of=\"$payload\" status=none 2>/dev/null\n\
  payload_bytes=$(wc -c < \"$payload\")\n\
  if [ \"$payload_bytes\" -lt \"$len\" ]; then\n\
    rm -f \"$payload\"\n\
    exit 0\n\
  fi\n\
  if grep -aq '\"type\":\"request\"' \"$payload\"; then\n\
    n=$((n + 1))\n\
    touch \"$REQUEST_SEEN_DIR/$n\"\n\
    if [ -f \"$RESPONSES_DIR/$n\" ]; then\n\
      cat \"$RESPONSES_DIR/$n\"\n\
    fi\n\
  fi\n\
  rm -f \"$payload\"\n\
done\n"
}
