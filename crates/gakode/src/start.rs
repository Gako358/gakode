use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Starts the daemon the way the running user service was configured: through systemd if the
/// unit exists, otherwise detached from this process. Returns the spawned child in the
/// detached case, so the caller can notice it exiting early (e.g. on a broken config file)
/// instead of only ever timing out; a systemd unit's failures surface through its own logs.
pub fn ensure_daemon_started() -> anyhow::Result<Option<Child>> {
    if unit_exists() {
        let status = Command::new("systemctl")
            .args(["--user", "start", "gakode"])
            .status()?;
        if !status.success() {
            anyhow::bail!("systemctl --user start gakode failed");
        }
        Ok(None)
    } else {
        Ok(Some(spawn_detached(&std::env::current_exe()?)?))
    }
}

fn unit_exists() -> bool {
    Command::new("systemctl")
        .args(["--user", "cat", "gakode.service"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn spawn_detached(exe: &Path) -> anyhow::Result<Child> {
    use std::os::unix::process::CommandExt;
    Ok(Command::new(exe)
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?)
}
