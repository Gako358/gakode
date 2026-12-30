use std::time::Duration;

/// Timing knobs for starting and stopping a project's worker process.
/// Tests inject short values here so fake launcher scripts stay fast.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub start_timeout: Duration,
    pub stop_grace: Duration,
    pub kill_grace: Duration,
    /// Minimum spacing between automatic restarts after a crash; a second crash
    /// inside this window goes straight to `Failed` instead of restarting again.
    pub restart_window: Duration,
    /// A jailed start refuses a worker binary outside `/nix/store` (IF-02).
    /// Tests disable this to point at fake scripts anywhere.
    pub require_nix_store: bool,
    /// Upper bound on `Projects::shutdown` stopping every project at once.
    pub shutdown_budget: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            start_timeout: Duration::from_secs(21 * 60),
            stop_grace: Duration::from_secs(10),
            kill_grace: Duration::from_secs(2),
            restart_window: Duration::from_secs(60),
            require_nix_store: true,
            shutdown_budget: Duration::from_secs(75),
        }
    }
}
