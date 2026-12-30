mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use common::{
    TempDir, env_with, project_root, ready_frame_file, settings_for, test_paths, wait_for_file,
    write_script,
};
use gakode_contracts::{
    FromWorker, OpenMode, ProjectState, ProjectSummary, Projects, ServiceError, StartFailureKind,
    ToWorker, WorkerError, WorkerRequest, WorkerResponse,
};
use gakode_core::ProjectId;
use gakode_projects::{Limits, ProjectService};
use tokio_util::sync::CancellationToken;

fn fast_limits() -> Limits {
    Limits {
        start_timeout: Duration::from_secs(5),
        stop_grace: Duration::from_millis(50),
        kill_grace: Duration::from_millis(500),
        require_nix_store: false,
        ..Limits::default()
    }
}

async fn wait_for<F: Fn(&ProjectState) -> bool>(
    mut rx: tokio::sync::watch::Receiver<Vec<ProjectSummary>>,
    id: &ProjectId,
    pred: F,
    timeout: Duration,
) -> ProjectState {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(s) = rx.borrow().iter().find(|s| &s.id == id)
            && pred(&s.state)
        {
            return s.state.clone();
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for state");
        }
        let _ = tokio::time::timeout(remaining, rx.changed()).await;
    }
}

fn response_frame_file(
    dir: &Path,
    name: &str,
    id: u64,
    response: WorkerResponse,
) -> std::path::PathBuf {
    let message = FromWorker::Response { id, response };
    let json = serde_json::to_vec(&message).unwrap();
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&(json.len() as u32).to_be_bytes());
    buf.extend_from_slice(&json);
    let path = dir.join(name);
    std::fs::write(&path, buf).unwrap();
    path
}

async fn wait_for_bytes(path: &Path, timeout: Duration) -> Vec<u8> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(bytes) = std::fs::read(path)
            && !bytes.is_empty()
        {
            return bytes;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {}", path.display());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn parse_to_worker_frames(bytes: &[u8]) -> Vec<ToWorker> {
    let mut frames = Vec::new();
    let mut offset = 0;
    while offset + 4 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4;
        assert!(
            offset + len <= bytes.len(),
            "truncated frame payload: len={len}, remaining={}",
            bytes.len().saturating_sub(offset)
        );
        let frame: ToWorker = serde_json::from_slice(&bytes[offset..offset + len]).unwrap();
        frames.push(frame);
        offset += len;
    }
    assert_eq!(offset, bytes.len(), "trailing bytes in worker dump");
    frames
}

#[tokio::test]
async fn ready_reaches_ready_state() {
    let dir = TempDir::new("ready");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(state, ProjectState::Ready));

    let ready = service.ready(&id).await.unwrap();
    assert_eq!(ready.mcp.len(), 1);
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn exit_codes_map_to_failure_kinds() {
    for (code, kind) in [
        (2, StartFailureKind::BadConfig),
        (3, StartFailureKind::RootRefused),
        (4, StartFailureKind::JailUnavailable),
        (7, StartFailureKind::WorkerCrashed),
    ] {
        let dir = TempDir::new("exitcode");
        let launcher = dir.path().join("launcher.sh");
        write_script(&launcher, "#!/bin/sh\nexit \"$FAKE_EXIT_CODE\"\n");

        let settings = settings_for(Path::new("/bin/true"), &launcher, true);
        let service =
            ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
        service.set_client_env(env_with(&[("FAKE_EXIT_CODE", &code.to_string())]));

        let root = project_root(dir.path(), true);
        let id = service.open(root, OpenMode::Default).await.unwrap();
        let state = wait_for(
            service.watch(),
            &id,
            |s| matches!(s, ProjectState::Failed { .. }),
            Duration::from_secs(5),
        )
        .await;
        let failure = match state {
            ProjectState::Failed { failure } => failure,
            _ => panic!("exit code {code}: expected Failed state"),
        };
        assert_eq!(
            failure.kind, kind,
            "exit code {code}: unexpected failure kind"
        );
    }
}

#[tokio::test]
async fn slow_start_reports_progress() {
    let dir = TempDir::new("slow");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\necho step-one 1>&2\nsleep 0.05\necho step-two 1>&2\nsleep 0.05\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();

    let mut seen = Vec::new();
    let mut rx = service.watch();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(s) = rx.borrow().iter().find(|s| s.id == id) {
            if let ProjectState::Starting { detail, .. } = &s.state
                && seen.last() != Some(detail)
            {
                seen.push(detail.clone());
            }
            if matches!(s.state, ProjectState::Ready) {
                break;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out, saw details: {seen:?}");
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    }
    assert!(seen.contains(&"step-one".to_string()), "saw: {seen:?}");
    assert!(seen.contains(&"step-two".to_string()), "saw: {seen:?}");
}

#[tokio::test]
async fn crash_restarts_once() {
    let dir = TempDir::new("crash");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\necho x >> \"$COUNTER_FILE\"\nn=$(wc -l < \"$COUNTER_FILE\")\ncat \"$READY_FRAME\"\nif [ \"$n\" -eq 1 ]; then\n  sleep 0.05\n  exit 1\nelse\n  cat >/dev/null\nfi\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();

    // Ready, then crash, then the one automatic restart should bring it back to Ready.
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(state, ProjectState::Ready));

    let count = std::fs::read_to_string(&counter).unwrap().lines().count();
    assert_eq!(count, 2, "expected exactly one restart");
}

#[tokio::test]
async fn sigterm_waits_for_cleanup() {
    let dir = TempDir::new("sigterm");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let marker = dir.path().join("marker");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'sleep 0.1; echo done > \"$MARKER\"; exit 0' TERM\ncat \"$READY_FRAME\"\nsleep 10 &\nwait $!\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        start_timeout: Duration::from_secs(5),
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("MARKER", &marker.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    service.close(&id).await.unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "done");
}

#[tokio::test]
async fn unjailed_without_confirmation_is_refused() {
    let dir = TempDir::new("unjailed");
    let settings = settings_for(Path::new("/bin/true"), Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    let root = project_root(dir.path(), true);
    let result = service
        .open(root, OpenMode::Unjailed { confirmed: false })
        .await;
    assert!(matches!(result, Err(ServiceError::NeedsConfirmation)));
}

#[tokio::test]
async fn discover_lists_new_roots() {
    let dir = TempDir::new("discover");
    let base = dir.path().join("Projects");
    std::fs::create_dir_all(base.join("alpha")).unwrap();
    std::fs::create_dir_all(base.join("beta")).unwrap();

    let settings_json = serde_json::json!({
        "worker": "/bin/true",
        "jail": { "enable": false, "launcher": "/bin/true" },
        "projects": { "discover": [base] },
    });
    let settings = gakode_contracts::testing::test_settings(settings_json, Vec::new());
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();

    let mut found = service.discover().await.unwrap();
    found.sort();
    assert_eq!(found.len(), 2);
    assert!(found[0].ends_with("alpha"));
    assert!(found[1].ends_with("beta"));
}

/// Fix 1: build_command never set the working directory.
#[tokio::test]
async fn working_directory_is_the_project_root() {
    let dir = TempDir::new("cwd");
    let script = dir.path().join("worker.sh");
    write_script(&script, "#!/bin/sh\npwd > \"$PWD_FILE\"\ncat >/dev/null\n");

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    let pwd_file = dir.path().join("pwd");
    service.set_client_env(env_with(&[("PWD_FILE", &pwd_file.display().to_string())]));

    let root = project_root(dir.path(), false);
    let canonical_root = std::fs::canonicalize(&root).unwrap();
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let seen = wait_for_file(&pwd_file, Duration::from_secs(2)).await;
    assert_eq!(seen.trim(), canonical_root.to_str().unwrap());
    service.close(&id).await.unwrap();
}

/// HOME must come from the daemon's own environment, not the client's,
/// whose allowlist lacks it.
#[tokio::test]
async fn worker_gets_home_from_the_daemon_environment_not_the_client() {
    let dir = TempDir::new("daemon-home");
    let script = dir.path().join("worker.sh");
    write_script(
        &script,
        "#!/bin/sh\nprintf '%s' \"$HOME\" > \"$HOME_FILE\"\ncat >/dev/null\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    let home_file = dir.path().join("home");
    service.set_client_env(env_with(&[("HOME_FILE", &home_file.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let seen = wait_for_file(&home_file, Duration::from_secs(2)).await;
    assert_eq!(seen, std::env::var("HOME").unwrap());
    service.close(&id).await.unwrap();
}

/// Fix 2: projects.json must be 0600 and written atomically.
#[tokio::test]
async fn projects_json_is_written_0600() {
    let dir = TempDir::new("persist-mode");
    let settings = settings_for(Path::new("/bin/true"), Path::new("/bin/true"), false);
    let paths = test_paths(dir.path());
    let service = ProjectService::with_limits(settings, paths.clone(), fast_limits()).unwrap();
    let root = project_root(dir.path(), true);
    service.open(root, OpenMode::Default).await.unwrap();

    let mode = std::fs::metadata(paths.projects())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

/// Fix 2: a persist failure must be surfaced, not dropped.
#[tokio::test]
async fn open_fails_when_the_state_dir_is_not_writable() {
    let dir = TempDir::new("persist-fail");
    let settings = settings_for(Path::new("/bin/true"), Path::new("/bin/true"), false);
    let paths = test_paths(dir.path());
    let service = ProjectService::with_limits(settings, paths.clone(), fast_limits()).unwrap();
    std::fs::set_permissions(&paths.state_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

    let root = project_root(dir.path(), true);
    let result = service.open(root, OpenMode::Default).await;
    std::fs::set_permissions(&paths.state_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        matches!(result, Err(ServiceError::Failed { .. })),
        "{result:?}"
    );
}

/// Fix 3: IF-02 - a jailed start needs a worker path under /nix/store.
#[tokio::test]
async fn jailed_worker_outside_nix_store_fails_with_bad_config() {
    let dir = TempDir::new("nixstore");
    let launcher = dir.path().join("launcher.sh");
    write_script(&launcher, "#!/bin/sh\nexit 0\n");
    let worker = dir.path().join("worker-bin");
    std::fs::write(&worker, "").unwrap();

    let settings = settings_for(&worker, &launcher, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), Limits::default()).unwrap();
    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    match state {
        ProjectState::Failed { failure } => {
            assert_eq!(failure.kind, StartFailureKind::BadConfig);
            assert!(
                failure.message.contains("/nix/store"),
                "{}",
                failure.message
            );
            assert!(
                !failure.can_open_unjailed,
                "BadConfig must refuse unjailed too"
            );
        }
        other => panic!("unexpected state: {other:?}"),
    }
}

/// Fix 4: a worker() call in flight when the process dies must resolve, not hang.
#[tokio::test]
async fn worker_calls_get_crashed_when_the_process_dies() {
    let dir = TempDir::new("pending-crash");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\ncat \"$READY_FRAME\"\nsleep 0.2\nexit 1\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let call = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                .await
        })
    };
    let result = tokio::time::timeout(Duration::from_secs(3), call)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(result, Err(WorkerError::Crashed { .. })),
        "{result:?}"
    );
}

/// M1-AC-11 R06: cancellation during startup/readiness wait must not dispatch,
/// and a later request still works once the worker is ready.
#[tokio::test]
async fn cancelled_wait_does_not_dispatch_and_next_request_succeeds() {
    let dir = TempDir::new("cancel-wait");
    let worker = dir.path().join("worker.sh");
    let launcher = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let context = response_frame_file(
        dir.path(),
        "context.bin",
        1,
        WorkerResponse::Context { files: Vec::new() },
    );
    let stdin_dump = dir.path().join("stdin.dump");
    write_script(
        &worker,
        "#!/bin/sh\ncat \"$READY_FRAME\"\n: > \"$STDIN_DUMP\"\nwhile :; do\n  hdr=\"$(mktemp)\"\n  dd bs=1 count=4 of=\"$hdr\" status=none || true\n  hdr_bytes=$(wc -c < \"$hdr\")\n  if [ \"$hdr_bytes\" -lt 4 ]; then\n    cat \"$hdr\" >> \"$STDIN_DUMP\"\n    rm -f \"$hdr\"\n    exit 0\n  fi\n  cat \"$hdr\" >> \"$STDIN_DUMP\"\n  set -- $(od -An -N4 -t u1 \"$hdr\")\n  len=$((($1 << 24) + ($2 << 16) + ($3 << 8) + $4))\n  rm -f \"$hdr\"\n\n  payload=\"$(mktemp)\"\n  dd bs=1 count=\"$len\" of=\"$payload\" status=none || true\n  cat \"$payload\" >> \"$STDIN_DUMP\"\n  payload_bytes=$(wc -c < \"$payload\")\n  if [ \"$payload_bytes\" -lt \"$len\" ]; then\n    rm -f \"$payload\"\n    exit 0\n  fi\n\n  if grep -aq '\"type\":\"request\"' \"$payload\"; then\n    rm -f \"$payload\"\n    cat \"$CONTEXT_FRAME\"\n    cat >> \"$STDIN_DUMP\"\n    exit 0\n  fi\n  rm -f \"$payload\"\ndone\n",
    );
    write_script(
        &launcher,
        "#!/bin/sh\nsleep 0.3\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\n[ $# -gt 0 ] && shift\nexec \"$@\"\n",
    );

    let settings = settings_for(&worker, &launcher, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("CONTEXT_FRAME", &context.display().to_string()),
        ("STDIN_DUMP", &stdin_dump.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root.clone(), OpenMode::Default).await.unwrap();

    let cancel = CancellationToken::new();
    let cancelled_call = {
        let service = service.clone();
        let id = id.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, cancel)
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel.cancel();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), cancelled_call)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(cancelled, Err(WorkerError::Cancelled)),
        "{cancelled:?}"
    );

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    service.ready(&id).await.unwrap();

    let response = tokio::time::timeout(
        Duration::from_secs(2),
        service.worker(&id, WorkerRequest::Context, None, CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response, WorkerResponse::Context { files: Vec::new() });

    let dumped = wait_for_bytes(&stdin_dump, Duration::from_secs(2)).await;
    let frames = parse_to_worker_frames(&dumped);
    assert_eq!(
        frames.len(),
        2,
        "unexpected worker dispatch sequence: {frames:?}"
    );
    match &frames[0] {
        ToWorker::Init { init } => {
            assert_eq!(init.protocol, 1);
            assert_eq!(init.project, id);
            assert_eq!(init.root, root);
            assert!(init.jailed);
        }
        other => panic!("expected init frame first, got {other:?}"),
    }
    match &frames[1] {
        ToWorker::Request {
            id: request_id,
            req: WorkerRequest::Context,
        } => {
            assert_eq!(*request_id, 1);
        }
        other => panic!("expected single context request frame second, got {other:?}"),
    }
}

/// Fix 5: a worker that crashes right after Ready must not restart forever.
#[tokio::test]
async fn crash_loop_is_rate_limited() {
    let dir = TempDir::new("crashloop");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\necho x >> \"$COUNTER_FILE\"\ncat \"$READY_FRAME\"\nsleep 0.05\nexit 1\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        restart_window: Duration::from_secs(5),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();

    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(state, ProjectState::Failed { .. }));
    let count = std::fs::read_to_string(&counter).unwrap().lines().count();
    assert_eq!(
        count, 2,
        "expected exactly one restart even though every attempt reached Ready"
    );
}

/// Fix 6: the failure message must be the last stderr line, not a generic one.
#[tokio::test]
async fn failure_message_is_the_last_stderr_line() {
    let dir = TempDir::new("stderr-msg");
    let launcher = dir.path().join("launcher.sh");
    write_script(
        &launcher,
        "#!/bin/sh\necho 'root refused: outside $HOME' 1>&2\nexit 3\n",
    );

    let settings = settings_for(Path::new("/bin/true"), &launcher, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    match state {
        ProjectState::Failed { failure } => {
            assert_eq!(failure.kind, StartFailureKind::RootRefused);
            assert_eq!(failure.message, "root refused: outside $HOME");
        }
        other => panic!("unexpected state: {other:?}"),
    }
}

/// Fix 7: unjailed mode is not remembered across a daemon restart, and a closed
/// project started on demand is always jailed (IF-12).
#[tokio::test]
async fn unjailed_mode_is_not_remembered_after_daemon_restart() {
    let dir = TempDir::new("restart-unjailed");
    let script = dir.path().join("worker.sh");
    let launcher = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let body = "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n";
    write_script(&script, body);
    write_script(&launcher, body);

    let settings = settings_for(&script, &launcher, true);
    let paths = test_paths(dir.path());
    let service = ProjectService::with_limits(settings, paths.clone(), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));
    let root = project_root(dir.path(), true);
    let id = service
        .open(root, OpenMode::Unjailed { confirmed: true })
        .await
        .unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    let before = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(!before.jailed);
    service.close(&id).await.unwrap();

    // A fresh service over the same persisted state, as after a daemon restart.
    let settings2 = settings_for(&script, &launcher, true);
    let service2 = ProjectService::with_limits(settings2, paths, fast_limits()).unwrap();
    service2.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));
    service2.ready(&id).await.unwrap();
    let after = service2
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        after.jailed,
        "a closed project started on demand is always jailed"
    );
}

/// Fix 7: a failed dev shell shows up as a warning, not a failure.
#[tokio::test]
async fn failed_dev_shell_becomes_a_warning() {
    let dir = TempDir::new("devshell-warn");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\necho 'warning: dev shell evaluation failed, continuing without it' 1>&2\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        summary
            .warnings
            .iter()
            .any(|w| w.to_ascii_lowercase().contains("dev shell")),
        "warnings: {:?}",
        summary.warnings
    );
}

/// Fix 7: every project stops at the same time, bounded well under the 75 s budget.
#[tokio::test]
async fn shutdown_stops_all_projects_concurrently_within_budget() {
    let dir = TempDir::new("shutdown-all");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        stop_grace: Duration::from_millis(100),
        kill_grace: Duration::from_millis(200),
        shutdown_budget: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let mut ids = Vec::new();
    for i in 0..3 {
        let root = dir.path().join(format!("proj{i}"));
        std::fs::create_dir_all(&root).unwrap();
        ids.push(service.open(root, OpenMode::Default).await.unwrap());
    }
    for id in &ids {
        wait_for(
            service.watch(),
            id,
            |s| matches!(s, ProjectState::Ready),
            Duration::from_secs(5),
        )
        .await;
    }

    let start = tokio::time::Instant::now();
    service.shutdown().await;
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown took {elapsed:?}, should be bounded and concurrent"
    );
    for id in &ids {
        let summary = service
            .watch()
            .borrow()
            .iter()
            .find(|s| &s.id == id)
            .cloned()
            .unwrap();
        assert!(
            matches!(summary.state, ProjectState::Closed),
            "{:?}",
            summary.state
        );
    }
}

/// Fix 7: SIGTERM must still reach a jailed launcher mid dev-shell evaluation.
#[tokio::test]
async fn sigterm_reaches_a_launcher_still_evaluating_the_dev_shell() {
    let dir = TempDir::new("sigterm-devshell");
    let script = dir.path().join("worker.sh");
    let marker = dir.path().join("marker");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'echo done > \"$MARKER\"; exit 0' TERM\necho 'dev shell: evaluating...' 1>&2\nsleep 10 &\nwait $!\n",
    );

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("MARKER", &marker.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let has_warning = service
            .watch()
            .borrow()
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|s| s.warnings.iter().any(|w| w.contains("dev shell")));
        if has_warning {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("the dev-shell warning never showed up");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    service.close(&id).await.unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "done");
}

/// Fix 7: forget stops the worker, drops the project, and refuses an unknown id.
#[tokio::test]
async fn forget_stops_the_worker_and_removes_the_project() {
    let dir = TempDir::new("forget");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");

    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let paths = test_paths(dir.path());
    let service = ProjectService::with_limits(settings, paths.clone(), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    service.forget(&id).await.unwrap();
    assert!(
        service.watch().borrow().iter().all(|s| s.id != id),
        "a forgotten project must leave the overview list"
    );
    let persisted: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(paths.projects()).unwrap()).unwrap();
    assert_eq!(persisted.as_array().unwrap().len(), 0);

    let result = service.forget(&id).await;
    assert!(matches!(result, Err(ServiceError::NotFound)));
}

#[tokio::test]
async fn discover_without_roots_is_invalid() {
    let dir = TempDir::new("discover-no-roots");
    let settings = settings_for(Path::new("/bin/true"), Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();

    let result = service.discover().await;
    assert_eq!(
        result,
        Err(ServiceError::Invalid {
            message: "no project roots set (projects.discover)".into()
        })
    );
}

/// The root is a regular file so the failure does not depend on filesystem permissions.
#[tokio::test]
async fn discover_with_unreadable_root_and_nothing_found_is_failed() {
    let dir = TempDir::new("discover-unreadable");
    let not_a_dir = dir.path().join("not-a-dir");
    std::fs::write(&not_a_dir, "").unwrap();

    let settings_json = serde_json::json!({
        "worker": "/bin/true",
        "jail": { "enable": false, "launcher": "/bin/true" },
        "projects": { "discover": [not_a_dir.clone()] },
    });
    let settings = gakode_contracts::testing::test_settings(settings_json, Vec::new());
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();

    let result = service.discover().await;
    match result {
        Err(ServiceError::Failed { message }) => {
            assert!(
                message.starts_with(&format!("cannot read {}: ", not_a_dir.display())),
                "{message}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn discover_with_unreadable_root_still_lists_a_project_found_elsewhere() {
    let dir = TempDir::new("discover-unreadable-partial");
    let not_a_dir = dir.path().join("not-a-dir");
    std::fs::write(&not_a_dir, "").unwrap();
    let base = dir.path().join("Projects");
    std::fs::create_dir_all(base.join("gamma")).unwrap();

    let settings_json = serde_json::json!({
        "worker": "/bin/true",
        "jail": { "enable": false, "launcher": "/bin/true" },
        "projects": { "discover": [not_a_dir, base] },
    });
    let settings = gakode_contracts::testing::test_settings(settings_json, Vec::new());
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();

    let found = service.discover().await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].ends_with("gamma"));
}
