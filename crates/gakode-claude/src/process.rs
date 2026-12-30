use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::Child;
use tokio::time::sleep;

const GRACE: Duration = Duration::from_secs(2);

fn signal_group(pid: u32, sig: Signal) {
    if let Some(p) = Pid::from_raw(pid as i32) {
        let _ = kill_process_group(p, sig);
    }
}

/// Sends TERM to the whole process group (claude and anything it spawned,
/// such as the mcp-bridge), then KILL after a 2 s grace period if it has not
/// exited, and reaps it either way (Required behaviour: Cancellation). The
/// command is spawned with `process_group(0)` so this signals the group, not
/// just the direct child.
pub(crate) async fn terminate(child: &mut Child) {
    match child.id() {
        Some(pid) => {
            signal_group(pid, Signal::TERM);
            tokio::select! {
                _ = child.wait() => {}
                _ = sleep(GRACE) => {
                    signal_group(pid, Signal::KILL);
                    let _ = child.wait().await;
                }
            }
        }
        None => {
            let _ = child.wait().await;
        }
    }
}
