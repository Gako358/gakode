use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gakode_contracts::testing::test_settings;
use gakode_contracts::{FromWorker, McpStatus, SettingsHandle, WorkerReady};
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
