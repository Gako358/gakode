use std::io::Read;
use std::path::Path;
use std::process::Child;
use std::time::{Duration, Instant};

use gakode_core::Paths;
use gakode_tui::{Client, ClientError, ViewSpec};

use crate::start;

const REEXEC_GUARD: &str = "GAKODE_REEXEC";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

pub async fn attach() -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    paths.ensure()?;
    let client = match connect(&paths).await {
        Ok(client) => client,
        Err(ClientError::NotRunning) => {
            let child = start::ensure_daemon_started()?;
            connect_after_start(&paths, child, CONNECT_TIMEOUT).await?
        }
        Err(err) => return Err(err.into()),
    };
    let registry = crate::views::registry();
    gakode_tui::run(client, registry, ViewSpec::overview()).await?;
    Ok(())
}

/// Connects to the daemon, re-executing the daemon's own binary once on a protocol mismatch
/// (the home-manager `keep-old` unit keeps an older daemon running after a switch).
pub async fn connect(paths: &Paths) -> Result<Client, ClientError> {
    match Client::connect(paths).await {
        Err(ClientError::Mismatch { exe, .. }) if std::env::var_os(REEXEC_GUARD).is_none() => {
            reexec(&exe)
        }
        other => other,
    }
}

/// Waits for the socket to appear after `start.rs` just spawned the daemon. `child` is `None`
/// when a systemd unit started it instead (its failures surface through the unit's own logs).
/// If the detached process exits first, e.g. on a broken config file, its captured stderr
/// becomes this error instead of a generic connection timeout.
async fn connect_after_start(
    paths: &Paths,
    mut child: Option<Child>,
    timeout: Duration,
) -> anyhow::Result<Client> {
    let deadline = Instant::now() + timeout;
    loop {
        match connect(paths).await {
            Ok(client) => return Ok(client),
            Err(ClientError::NotRunning) => {
                if let Some(c) = &mut child
                    && let Some(status) = c.try_wait()?
                {
                    let mut stderr = String::new();
                    if let Some(mut s) = c.stderr.take() {
                        let _ = s.read_to_string(&mut stderr);
                    }
                    anyhow::bail!(
                        "the daemon exited before starting ({status}): {}",
                        stderr.trim()
                    );
                }
                if Instant::now() >= deadline {
                    anyhow::bail!("timed out waiting for the daemon to start");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn reexec(exe: &Path) -> ! {
    use std::os::unix::process::CommandExt;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let err = std::process::Command::new(exe)
        .args(args)
        .env(REEXEC_GUARD, "1")
        .exec();
    eprintln!("failed to re-execute {}: {err}", exe.display());
    std::process::exit(1);
}
