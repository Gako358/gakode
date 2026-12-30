use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

const GRACE: Duration = Duration::from_secs(2);
/// How long we wait for a process's stdout/stderr pipes to reach EOF once it
/// has exited or been killed, before giving up. A detached grandchild can
/// keep a pipe open indefinitely; the call must still return, with whatever
/// was already read.
const DRAIN_GRACE: Duration = Duration::from_millis(300);

/// Provider-credential environment variables that must never reach a
/// spawned shell/git/hook command, even if they leaked into our own process
/// environment.
const CREDENTIAL_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
];

pub(crate) fn strip_credential_env(cmd: &mut Command) {
    for key in CREDENTIAL_ENV_VARS {
        cmd.env_remove(key);
    }
}

pub(crate) enum RunOutcome {
    Exited {
        code: Option<i32>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// Whatever was read before the timeout fired; never discarded, so the
    /// model can still see how far the command got.
    TimedOut {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// Whatever was read before cancellation; never discarded, for the same
    /// reason as `TimedOut`.
    Cancelled {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    SpawnFailed(std::io::Error),
}

enum Interrupted {
    Cancel,
    Timeout,
}

pub(crate) fn signal_group(pid: u32, sig: Signal) {
    if let Some(p) = Pid::from_raw(pid as i32) {
        let _ = kill_process_group(p, sig);
    }
}

/// Sends TERM to the process group, then KILL after a 2 s grace period if it
/// has not exited, and reaps it either way.
pub(crate) async fn terminate(child: &mut Child) -> Option<std::process::ExitStatus> {
    match child.id() {
        Some(pid) => {
            signal_group(pid, Signal::TERM);
            tokio::select! {
                status = child.wait() => status.ok(),
                _ = sleep(GRACE) => {
                    signal_group(pid, Signal::KILL);
                    child.wait().await.ok()
                }
            }
        }
        None => child.wait().await.ok(),
    }
}

/// Reads `pipe` to EOF into `into`, always draining it so a chatty writer
/// never blocks on a full pipe, but keeping at most the first `cap` bytes
/// when one is given (`None` keeps everything). `into` is shared with the
/// caller so that aborting this task (because the pipe never reaches EOF,
/// e.g. a detached grandchild still holds it open) never loses whatever was
/// already read: the caller just reads `into` after giving up on waiting.
async fn read_capped(
    mut pipe: impl AsyncRead + Unpin,
    cap: Option<usize>,
    into: Arc<Mutex<Vec<u8>>>,
) {
    let mut scratch = [0u8; 8192];
    loop {
        match pipe.read(&mut scratch).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut buf = into.lock().expect("buffer lock is never poisoned");
                match cap {
                    Some(cap) if buf.len() < cap => {
                        let take = (cap - buf.len()).min(n);
                        buf.extend_from_slice(&scratch[..take]);
                    }
                    Some(_) => {}
                    None => buf.extend_from_slice(&scratch[..n]),
                }
            }
        }
    }
}

fn take_buffer(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    std::mem::take(&mut *buf.lock().expect("buffer lock is never poisoned"))
}

/// Runs `argv` directly (no shell), in its own process group, capturing
/// stdout and stderr. Cancellation and timeout both terminate the whole
/// group per `terminate`, and both still return whatever output had
/// already been captured. `cap` bounds how many bytes of each stream are
/// kept in memory (`None` keeps everything, for `Exec::run`'s own
/// truncate-with-saved-file behaviour).
pub(crate) async fn run_capturing(
    argv: &[String],
    cwd: Option<&Path>,
    stdin: Option<&[u8]>,
    timeout: Duration,
    cancel: &CancellationToken,
    cap: Option<usize>,
) -> RunOutcome {
    let Some(program) = argv.first() else {
        return RunOutcome::SpawnFailed(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty command",
        ));
    };
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..]);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.process_group(0);
    strip_credential_env(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return RunOutcome::SpawnFailed(err),
    };

    let stdout_pipe = child.stdout.take().expect("stdout is piped");
    let stderr_pipe = child.stderr.take().expect("stderr is piped");
    let stdout_buf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::new()));
    let stdout_task = tokio::spawn(read_capped(stdout_pipe, cap, stdout_buf.clone()));
    let stderr_task = tokio::spawn(read_capped(stderr_pipe, cap, stderr_buf.clone()));
    let stdout_abort = stdout_task.abort_handle();
    let stderr_abort = stderr_task.abort_handle();
    if let Some(data) = stdin
        && let Some(mut pipe) = child.stdin.take()
    {
        let data = data.to_vec();
        tokio::spawn(async move {
            let _ = pipe.write_all(&data).await;
        });
    }

    let result = tokio::select! {
        status = child.wait() => Ok(status),
        _ = cancel.cancelled() => { terminate(&mut child).await; Err(Interrupted::Cancel) }
        _ = sleep(timeout) => { terminate(&mut child).await; Err(Interrupted::Timeout) }
    };

    // Give each pipe a short chance to reach EOF; if it does not (a
    // detached grandchild can hold it open indefinitely), abort the reader
    // task rather than wait forever. Either way `take_buffer` returns
    // whatever was read, since `read_capped` writes into it incrementally.
    if tokio::time::timeout(DRAIN_GRACE, stdout_task)
        .await
        .is_err()
    {
        stdout_abort.abort();
    }
    if tokio::time::timeout(DRAIN_GRACE, stderr_task)
        .await
        .is_err()
    {
        stderr_abort.abort();
    }
    let stdout = take_buffer(&stdout_buf);
    let stderr = take_buffer(&stderr_buf);

    match result {
        Ok(Ok(status)) => RunOutcome::Exited {
            code: status.code(),
            stdout,
            stderr,
        },
        Ok(Err(err)) => RunOutcome::SpawnFailed(err),
        Err(Interrupted::Cancel) => RunOutcome::Cancelled { stdout, stderr },
        Err(Interrupted::Timeout) => RunOutcome::TimedOut { stdout, stderr },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_capped_bounds_memory_while_draining_everything() {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("head -c 2000000 /dev/zero | tr '\\0' x");
        cmd.stdout(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn sh");
        let pipe = child.stdout.take().expect("stdout is piped");
        let buf = Arc::new(Mutex::new(Vec::new()));
        read_capped(pipe, Some(1000), buf.clone()).await;
        let data = take_buffer(&buf);
        assert_eq!(data.len(), 1000, "retained data must be capped");
        let status = child.wait().await.expect("reap child");
        assert!(
            status.success(),
            "the producer must not be blocked by our cap"
        );
    }

    #[tokio::test]
    async fn strip_credential_env_removes_provider_keys() {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("echo \"[$ANTHROPIC_API_KEY]\"");
        cmd.env("ANTHROPIC_API_KEY", "leaked-secret");
        cmd.stdout(Stdio::piped());
        strip_credential_env(&mut cmd);
        let mut child = cmd.spawn().expect("spawn sh");
        let mut out = String::new();
        child
            .stdout
            .take()
            .expect("stdout is piped")
            .read_to_string(&mut out)
            .await
            .expect("read output");
        child.wait().await.expect("reap child");
        assert_eq!(
            out.trim(),
            "[]",
            "ANTHROPIC_API_KEY must not reach the child"
        );
    }

    #[tokio::test]
    async fn run_capturing_returns_partial_output_on_timeout() {
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "echo partial; sleep 5".to_string(),
        ];
        let outcome = run_capturing(
            &argv,
            None,
            None,
            Duration::from_millis(200),
            &CancellationToken::new(),
            None,
        )
        .await;
        match outcome {
            RunOutcome::TimedOut { stdout, .. } => {
                assert_eq!(String::from_utf8_lossy(&stdout), "partial\n");
            }
            _ => panic!("expected TimedOut with the partial output"),
        }
    }

    #[tokio::test]
    async fn run_capturing_returns_partial_output_on_cancel() {
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "echo partial; sleep 5".to_string(),
        ];
        let cancel = CancellationToken::new();
        let delayed = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            delayed.cancel();
        });
        let outcome =
            run_capturing(&argv, None, None, Duration::from_secs(10), &cancel, None).await;
        match outcome {
            RunOutcome::Cancelled { stdout, .. } => {
                assert_eq!(String::from_utf8_lossy(&stdout), "partial\n");
            }
            _ => panic!("expected Cancelled with the partial output"),
        }
    }
}
