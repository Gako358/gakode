use std::path::{Path, PathBuf};

use gakode_contracts::{ToolCall, ToolResult};
use gakode_core::CallId;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub struct TempRoot {
    pub path: PathBuf,
}

impl TempRoot {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "gakode-tools-test-{label}-{}",
            CallId::new().as_str()
        ));
        std::fs::create_dir_all(&path).expect("create temp root");
        TempRoot { path }
    }

    /// A root outside every place `confine` allows (not under the project root, `/tmp` or
    /// `/nix/store`), for tests that prove an escape attempt is refused. `/tmp` itself is one
    /// of the allowed places, so it cannot stand in for "outside" the way it can for an
    /// unrelated project root. `/var/tmp` would do too, but the Nix build sandbox has no
    /// `/var`, so this uses `CARGO_TARGET_TMPDIR` instead: it is below the build's own target
    /// directory, which is outside the root, `/tmp` and `/nix/store` both in a checkout and in
    /// the sandbox (under `/build/...`), unless the checkout itself lies under `/tmp`.
    #[allow(dead_code)]
    pub fn new_outside_confine(label: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
        assert!(
            !base.starts_with("/tmp"),
            "CARGO_TARGET_TMPDIR ({}) is itself under /tmp, which confine allows; this test's \
             premise (a location outside the root, /tmp and /nix/store) does not hold when the \
             checkout lies under /tmp",
            base.display()
        );
        let path = base.join(format!(
            "gakode-tools-test-{label}-{}",
            CallId::new().as_str()
        ));
        std::fs::create_dir_all(&path).expect("create outside-confine root");
        TempRoot { path }
    }

    pub fn join(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// Each tests/*.rs file is its own binary and only uses a subset of this shared module.
#[allow(dead_code)]
pub async fn call(
    tools: &gakode_tools::Tools,
    name: &str,
    args: Value,
    confine: bool,
) -> ToolResult {
    let call = ToolCall {
        id: CallId::new(),
        provider_id: String::new(),
        name: name.to_string(),
        args,
    };
    tools.call(&call, confine, CancellationToken::new()).await
}
