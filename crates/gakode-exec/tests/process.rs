mod common;

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use gakode_contracts::WorkerError;
use gakode_exec::Exec;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn timeout_kills_the_whole_process_group() {
    let dir = common::temp_dir();
    let pid_file = dir.join("pid");
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let script = format!("sleep 60 & echo $! > {}; wait", pid_file.display());
    let argv = vec!["/bin/sh".to_string(), "-c".to_string(), script];

    let result = exec
        .run(
            &argv,
            None,
            Duration::from_millis(200),
            1_000_000,
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(WorkerError::Timeout)));

    tokio::time::sleep(Duration::from_millis(500)).await;
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !common::alive(pid),
        "the grandchild sleep survived the timeout"
    );
}

#[tokio::test]
async fn cancel_kills_the_whole_process_group() {
    let dir = common::temp_dir();
    let pid_file = dir.join("pid");
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let script = format!("sleep 60 & echo $! > {}; wait", pid_file.display());
    let argv = vec!["/bin/sh".to_string(), "-c".to_string(), script];

    let cancel = CancellationToken::new();
    let delayed = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        delayed.cancel();
    });

    let result = exec
        .run(&argv, None, Duration::from_secs(60), 1_000_000, cancel)
        .await;
    assert!(matches!(result, Err(WorkerError::Cancelled)));

    tokio::time::sleep(Duration::from_millis(500)).await;
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !common::alive(pid),
        "the grandchild sleep survived cancellation"
    );
}

#[tokio::test]
async fn ignoring_term_is_still_killed_after_the_grace_period() {
    let dir = common::temp_dir();
    let pid_file = dir.join("pid");
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let script = format!(
        "trap '' TERM; echo $$ > {}; while :; do :; done",
        pid_file.display()
    );
    let argv = vec!["/bin/sh".to_string(), "-c".to_string(), script];

    let start = Instant::now();
    let result = exec
        .run(
            &argv,
            None,
            Duration::from_millis(100),
            1_000_000,
            CancellationToken::new(),
        )
        .await;
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(WorkerError::Timeout)));
    assert!(
        elapsed >= Duration::from_secs(2),
        "the KILL escalation should take at least the 2s grace period, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "the call must still return, took {elapsed:?}"
    );

    tokio::time::sleep(Duration::from_millis(200)).await;
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !common::alive(pid),
        "a program ignoring TERM must still be dead after KILL"
    );
}

#[tokio::test]
async fn call_returns_even_if_a_detached_grandchild_keeps_stdout_open() {
    let dir = common::temp_dir();
    let pid_file = dir.join("grandchild_pid");
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    // The grandchild inherits our stdout pipe but `setsid` gives it a new
    // process group, so it is not reachable through ours and does not
    // close the pipe when the top-level script exits.
    let script = format!(
        "setsid sh -c 'echo $$ > {}; exec sleep 30' & echo done",
        pid_file.display()
    );
    let argv = vec!["/bin/sh".to_string(), "-c".to_string(), script];

    let start = Instant::now();
    let output = exec
        .run(
            &argv,
            None,
            Duration::from_secs(10),
            1_000_000,
            CancellationToken::new(),
        )
        .await
        .expect("the call must still return a result");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "must not block on the detached grandchild's stdout, took {elapsed:?}"
    );
    assert_eq!(output.exit_code, Some(0));
    assert_eq!(
        output.stdout, "done\n",
        "output read before the drain grace period must not be discarded"
    );

    // Prove a grandchild genuinely escaped our process group (the scenario
    // this test exists to cover), instead of silently passing because
    // `setsid` was missing and no grandchild ever held the pipe open.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pid_text = std::fs::read_to_string(&pid_file).unwrap_or_else(|err| {
        panic!(
            "setsid must be available for this test to prove anything: \
             {pid_file:?} was never written ({err})"
        )
    });
    let pid: i32 = pid_text.trim().parse().expect("a pid");
    assert!(
        common::alive(pid),
        "the detached grandchild must still be running"
    );
}

#[tokio::test]
async fn output_over_the_limit_is_cut_with_the_full_text_kept_privately() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let marker_dir = Path::new("/tmp/gakode");
    let _ = std::fs::create_dir_all(marker_dir);
    let before: HashSet<_> = std::fs::read_dir(marker_dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();

    let argv = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "head -c 5000 /dev/zero | tr '\\0' x".to_string(),
    ];
    let output = exec
        .run(
            &argv,
            None,
            Duration::from_secs(5),
            200,
            CancellationToken::new(),
        )
        .await
        .expect("command runs");

    assert!(output.truncated);
    assert!(output.stdout.len() < 5000);

    let after: HashSet<_> = std::fs::read_dir(marker_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    let saved = after
        .difference(&before)
        .next()
        .expect("the full output was saved");
    let full = std::fs::read_to_string(saved).unwrap();
    assert_eq!(full.len(), 5000);
    assert!(full.chars().all(|c| c == 'x'));

    let dir_mode = std::fs::metadata(marker_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "/tmp/gakode must be private");
    let file_mode = std::fs::metadata(saved).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600, "the saved full output must be private");

    let _ = std::fs::remove_file(saved);
}
