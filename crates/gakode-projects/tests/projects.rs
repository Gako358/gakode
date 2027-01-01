mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use common::{
    TempDir, env_with, project_root, ready_frame_file, responsive_worker_script, settings_for,
    test_paths, wait_for_file, wait_for_marker, write_numbered_response, write_script,
};
use gakode_contracts::{
    FromWorker, OpenMode, ProjectState, ProjectSummary, Projects, ServiceError, StartFailureKind,
    ToWorker, ToolCall, ToolResult, WorkerError, WorkerRequest, WorkerResponse,
};
use gakode_core::{CallId, ChatId, ProjectId};
use gakode_projects::{Limits, ProjectService};
use serde_json::json;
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
            assert_eq!(init.protocol, gakode_contracts::PROTOCOL);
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

#[tokio::test]
async fn end_chat_on_a_closed_project_does_not_spawn_a_worker() {
    let dir = TempDir::new("endchat-closed");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let spawn_marker = dir.path().join("spawned-again");
    write_script(
        &script,
        "#!/bin/sh\necho spawned >> \"$SPAWN_MARKER\"\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("SPAWN_MARKER", &spawn_marker.display().to_string()),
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
    assert_eq!(
        std::fs::read_to_string(&spawn_marker)
            .unwrap()
            .lines()
            .count(),
        1,
        "the initial open should have spawned exactly once"
    );

    let result = service
        .worker(
            &id,
            WorkerRequest::EndChat {
                chat: ChatId::new(),
            },
            None,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(result, Ok(WorkerResponse::Done));
    let summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        matches!(summary.state, ProjectState::Closed),
        "{:?}",
        summary.state
    );
    assert_eq!(
        std::fs::read_to_string(&spawn_marker)
            .unwrap()
            .lines()
            .count(),
        1,
        "EndChat on a closed project must not spawn a worker"
    );
}

#[tokio::test]
async fn end_chat_on_a_live_project_is_forwarded_to_the_worker() {
    let dir = TempDir::new("endchat-live");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let responses = dir.path().join("responses");
    let seen = dir.path().join("seen");
    std::fs::create_dir_all(&seen).unwrap();
    write_script(&script, responsive_worker_script());
    write_numbered_response(&responses, 1, WorkerResponse::Done);

    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("RESPONSES_DIR", &responses.display().to_string()),
        ("REQUEST_SEEN_DIR", &seen.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let result = service
        .worker(
            &id,
            WorkerRequest::EndChat {
                chat: ChatId::new(),
            },
            None,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        result,
        Ok(WorkerResponse::Done),
        "a live EndChat must be answered by the real worker, not short-circuited"
    );
    wait_for_marker(&seen.join("1"), Duration::from_secs(2)).await;

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn idle_stop_claims_exactly_once_and_releases_the_worker() {
    let dir = TempDir::new("idle-once");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let marker = dir.path().join("marker");
    // The trap kills its own backgrounded sleep before exiting: otherwise that
    // orphaned grandchild would keep inheriting the child's stdout pipe and
    // delay EOF (and so ProjectState::Closed) well past this test's budget.
    write_script(
        &script,
        "#!/bin/sh\ntrap 'kill $! 2>/dev/null; echo done > \"$MARKER\"; exit 0' TERM\ncat \"$READY_FRAME\"\nsleep 10 &\nwait $!\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("MARKER", &marker.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service
        .idle_ticket(&id)
        .expect("a ready, jailed, idle project should offer a ticket");
    assert!(
        service.stop_if_idle(&id, ticket),
        "the first claim should succeed"
    );
    assert!(
        !service.stop_if_idle(&id, ticket),
        "a second claim for the same ticket must not also succeed"
    );

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        "done",
        "the real child should have been torn down through SIGTERM"
    );
}

#[tokio::test]
async fn idle_stop_on_one_project_leaves_another_untouched() {
    let dir = TempDir::new("idle-other");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root_a = dir.path().join("a");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::write(root_a.join("flake.nix"), "{}").unwrap();
    let root_b = dir.path().join("b");
    std::fs::create_dir_all(&root_b).unwrap();
    std::fs::write(root_b.join("flake.nix"), "{}").unwrap();

    let a = service.open(root_a, OpenMode::Default).await.unwrap();
    let b = service.open(root_b, OpenMode::Default).await.unwrap();
    for id in [&a, &b] {
        wait_for(
            service.watch(),
            id,
            |s| matches!(s, ProjectState::Ready),
            Duration::from_secs(5),
        )
        .await;
    }

    let ticket = service.idle_ticket(&a).unwrap();
    assert!(service.stop_if_idle(&a, ticket));
    wait_for(
        service.watch(),
        &a,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;

    let b_summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == b)
        .cloned()
        .unwrap();
    assert!(
        matches!(b_summary.state, ProjectState::Ready),
        "{:?}",
        b_summary.state
    );
    assert!(b_summary.jailed);

    service.close(&b).await.unwrap();
}

#[tokio::test]
async fn unjailed_projects_never_offer_an_idle_ticket() {
    let dir = TempDir::new("idle-unjailed");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), false);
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

    assert!(service.idle_ticket(&id).is_none());
    assert!(!service.stop_if_idle(&id, (0, 0)));

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn a_retained_c_user_background_job_blocks_the_idle_stop() {
    let dir = TempDir::new("idle-cuser");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let responses = dir.path().join("responses");
    let seen = dir.path().join("seen");
    std::fs::create_dir_all(&seen).unwrap();
    write_script(&script, responsive_worker_script());
    write_numbered_response(
        &responses,
        1,
        WorkerResponse::Tool {
            result: ToolResult::text("Started background job job-1: demo"),
        },
    );

    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("RESPONSES_DIR", &responses.display().to_string()),
        ("REQUEST_SEEN_DIR", &seen.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let call = ToolCall {
        id: CallId::new(),
        provider_id: String::new(),
        name: "gakode__shell_command".into(),
        args: json!({ "command": "sleep 5", "background": "demo" }),
    };
    let result = service
        .worker(
            &id,
            WorkerRequest::Tool {
                chat: ChatId::from("c-user"),
                call,
                confine: false,
            },
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        WorkerResponse::Tool {
            result: ToolResult::text("Started background job job-1: demo"),
        }
    );

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(
        !service.stop_if_idle(&id, ticket),
        "a retained background-job owner must block the idle stop, even for the synthetic c-user chat"
    );

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn a_pending_call_blocks_the_idle_stop() {
    let dir = TempDir::new("idle-pending");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let seen = dir.path().join("seen");
    std::fs::create_dir_all(&seen).unwrap();
    // No response files: this call is admitted and deliberately never answered.
    write_script(&script, responsive_worker_script());

    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        (
            "RESPONSES_DIR",
            &dir.path().join("responses").display().to_string(),
        ),
        ("REQUEST_SEEN_DIR", &seen.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let pending_call = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                .await
        })
    };
    wait_for_marker(&seen.join("1"), Duration::from_secs(2)).await;

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(
        !service.stop_if_idle(&id, ticket),
        "a call still in flight must block the idle stop"
    );

    service.close(&id).await.unwrap();
    let result = pending_call.await.unwrap();
    assert!(
        matches!(result, Err(WorkerError::Crashed { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_worker_call_concurrent_with_close_waits_and_resends_once() {
    let dir = TempDir::new("idle-concurrent");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let seen = dir.path().join("seen");
    let gen_counter = dir.path().join("gen-counter");
    std::fs::create_dir_all(&seen).unwrap();
    // Generation 1 never reads stdin and takes a moment to die after TERM,
    // widening the window to land the concurrent call while this project is
    // still Ready-but-closing. Generation 2+ is the responsive protocol
    // loop, so only a fresh start can ever touch `seen/`.
    write_script(
        &script,
        &format!(
            "#!/bin/sh\n\
n=$(( $(cat \"$GEN_COUNTER_FILE\" 2>/dev/null || echo 0) + 1 ))\n\
echo \"$n\" > \"$GEN_COUNTER_FILE\"\n\
if [ \"$n\" -eq 1 ]; then\n\
  trap 'kill $! 2>/dev/null; sleep 0.15; exit 0' TERM\n\
  cat \"$READY_FRAME\"\n\
  sleep 10 &\n\
  wait $!\n\
else\n\
{}\n\
fi\n",
            &responsive_worker_script()["#!/bin/sh\n".len()..]
        ),
    );

    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        (
            "RESPONSES_DIR",
            &dir.path().join("responses").display().to_string(),
        ),
        ("REQUEST_SEEN_DIR", &seen.display().to_string()),
        ("GEN_COUNTER_FILE", &gen_counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(service.stop_if_idle(&id, ticket));

    let concurrent_call = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                .await
        })
    };

    wait_for_marker(&seen.join("1"), Duration::from_secs(5)).await;
    assert!(
        !seen.join("2").exists(),
        "the call must be sent exactly once, not replayed"
    );

    concurrent_call.abort();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&gen_counter).unwrap().trim(),
        "2",
        "exactly one fresh generation should have started"
    );

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn a_ticket_is_stale_after_a_restart() {
    let dir = TempDir::new("idle-stale");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    service.restart(&id).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    assert!(
        !service.stop_if_idle(&id, ticket),
        "a ticket from the previous generation must not match after a restart"
    );

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn restart_during_idle_escalation_does_not_signal_the_replacement() {
    let dir = TempDir::new("idle-restart-race");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'kill $! 2>/dev/null; sleep 0.2; exit 0' TERM\ncat \"$READY_FRAME\"\nsleep 10 &\nwait $!\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(service.stop_if_idle(&id, ticket));
    // Race a real restart while the idle escalation above is still waiting
    // out stop_grace/the TERM trap's own delay.
    service.restart(&id).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    // The stale escalation task must never reach (or signal) the new
    // generation: give it its full kill_grace window and confirm the
    // restarted project is still Ready, not spuriously closed.
    tokio::time::sleep(limits.kill_grace + Duration::from_millis(200)).await;
    let summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        matches!(summary.state, ProjectState::Ready),
        "{:?}",
        summary.state
    );

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn idle_escalation_falls_back_to_kill_when_term_is_ignored() {
    let dir = TempDir::new("idle-kill");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    // TERM is ignored outright (no exit, so no chance to clean up the
    // background job either); block with a builtin loop instead of a
    // spawned `sleep`, so the eventual SIGKILL to this one process is
    // enough to close stdout immediately and confirm `Closed`.
    write_script(
        &script,
        "#!/bin/sh\ntrap '' TERM\ncat \"$READY_FRAME\"\nwhile :; do :; done\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(200),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(service.stop_if_idle(&id, ticket));

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;
}

#[tokio::test]
async fn idle_close_suppresses_crash_restart_even_on_nonzero_exit() {
    let dir = TempDir::new("idle-crash-suppress");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'kill $! 2>/dev/null; exit 1' TERM\ncat \"$READY_FRAME\"\nsleep 10 &\nwait $!\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(service.stop_if_idle(&id, ticket));

    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed | ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    assert!(
        matches!(state, ProjectState::Closed),
        "an intentional close exiting nonzero must still be Closed, never restarted or Failed: {state:?}"
    );
}

#[tokio::test]
async fn simultaneous_close_and_idle_stop_do_not_double_stop() {
    let dir = TempDir::new("idle-simultaneous");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let marker = dir.path().join("marker");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'kill $! 2>/dev/null; echo done >> \"$MARKER\"; exit 0' TERM\necho spawn >> \"$COUNTER\"\ncat \"$READY_FRAME\"\nsleep 10 &\nwait $!\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_secs(2),
        ..fast_limits()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("MARKER", &marker.display().to_string()),
        ("COUNTER", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    let close_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.close(&id).await })
    };
    // No `.await` happens between spawning `close_handle` and this call, so
    // on this single-threaded runtime `stop_if_idle`'s synchronous claim
    // always runs to completion before the spawned `close()` task is ever
    // polled: it must win.
    let claimed = service.stop_if_idle(&id, ticket);
    assert!(
        claimed,
        "stop_if_idle runs synchronously before the spawned close task is first polled, so it must win the claim"
    );
    close_handle.await.unwrap().unwrap();

    let summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        matches!(summary.state, ProjectState::Closed),
        "{:?}",
        summary.state
    );
    assert_eq!(
        std::fs::read_to_string(&marker)
            .unwrap()
            .lines()
            .filter(|l| *l == "done")
            .count(),
        1,
        "the worker must be signalled exactly once, not once per racing waiter"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1,
        "exactly one generation must have been spawned and closed, none restarted"
    );
}

#[tokio::test]
async fn cold_reopen_after_idle_stop_starts_exactly_one_fresh_worker() {
    let dir = TempDir::new("idle-reopen");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\necho x >> \"$COUNTER_FILE\"\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root.clone(), OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let ticket = service.idle_ticket(&id).unwrap();
    assert!(service.stop_if_idle(&id, ticket));
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;

    let reopened = service.open(root, OpenMode::Default).await.unwrap();
    assert_eq!(reopened, id);
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2,
        "the initial start plus exactly one fresh worker on reopen"
    );
}

#[tokio::test]
async fn many_waiters_and_a_restart_produce_one_worker_with_the_right_jail_mode() {
    let dir = TempDir::new("waiters-restart");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\n\
n=$(( $(wc -l < \"$COUNTER_FILE\" 2>/dev/null || echo 0) + 1 ))\n\
echo spawn >> \"$COUNTER_FILE\"\n\
if [ \"$n\" -eq 1 ]; then\n\
  trap 'kill $! 2>/dev/null; exit 0' TERM\n\
  cat \"$READY_FRAME\"\n\
  sleep 10 &\n\
  wait $!\n\
else\n\
  cat \"$READY_FRAME\"\n\
  cat >/dev/null\n\
fi\n",
    );

    // Config-default jail is enabled, but this project is opened unjailed;
    // a "loser" that claims the next generation with the config default
    // instead of preserving the restart's jail mode shows up afterwards as
    // `jailed == true`.
    let settings = settings_for(&script, Path::new("/bin/true"), true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(500),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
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

    // Spawned before any `.await`, so none of these run until the test
    // itself yields at `restart_handle.await` below.
    let waiters: Vec<_> = (0..3)
        .map(|_| {
            let cancel = CancellationToken::new();
            let handle = {
                let service = service.clone();
                let id = id.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    service
                        .worker(&id, WorkerRequest::Context, None, cancel)
                        .await
                })
            };
            (handle, cancel)
        })
        .collect();
    let restart_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.restart(&id).await })
    };

    restart_handle.await.unwrap().unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2,
        "exactly one restart must have produced exactly one fresh generation"
    );
    let summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        !summary.jailed,
        "the restart's jail mode must win over the config default"
    );

    for (_, cancel) in &waiters {
        cancel.cancel();
    }
    service.close(&id).await.unwrap();
    for (handle, _) in waiters {
        let _ = handle.await;
    }
}

#[tokio::test]
async fn restart_from_failed_starts_promptly() {
    let dir = TempDir::new("restart-failed");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\n\
n=$(( $(cat \"$COUNTER\" 2>/dev/null || echo 0) + 1 ))\n\
echo \"$n\" > \"$COUNTER\"\n\
if [ \"$n\" -eq 1 ]; then\n\
  exit 3\n\
fi\n\
cat \"$READY_FRAME\"\n\
cat >/dev/null\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    // Deliberately huge: if restart() treated Failed as live and escalated,
    // the bounded wait below would time out long before this elapses.
    let limits = Limits {
        stop_grace: Duration::from_secs(10),
        kill_grace: Duration::from_secs(10),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    assert!(
        matches!(&state, ProjectState::Failed { failure } if failure.kind == StartFailureKind::RootRefused),
        "{state:?}"
    );

    tokio::time::timeout(Duration::from_secs(2), service.restart(&id))
        .await
        .expect("restarting a Failed project must start promptly, not wait out an escalation")
        .unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(2),
    )
    .await;

    assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "2");
    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn close_twice_then_open_works() {
    let dir = TempDir::new("close-twice");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(&script, "#!/bin/sh\ncat \"$READY_FRAME\"\ncat >/dev/null\n");
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root.clone(), OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    service.close(&id).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;

    // Nothing live, nothing starting: must resolve at once, not escalate.
    tokio::time::timeout(Duration::from_millis(300), service.close(&id))
        .await
        .expect("closing an already-closed project must resolve immediately")
        .unwrap();

    let id2 = service.open(root, OpenMode::Default).await.unwrap();
    assert_eq!(id2, id);
    wait_for(
        service.watch(),
        &id2,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    service.close(&id).await.unwrap();
}

#[tokio::test]
async fn a_pending_call_of_a_dead_generation_gets_an_error() {
    let dir = TempDir::new("pending-dead-gen");
    let script = dir.path().join("launcher.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let seen = dir.path().join("seen");
    std::fs::create_dir_all(&seen).unwrap();
    // No response files: this call is admitted and deliberately never answered.
    write_script(&script, responsive_worker_script());

    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        (
            "RESPONSES_DIR",
            &dir.path().join("responses").display().to_string(),
        ),
        ("REQUEST_SEEN_DIR", &seen.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let pending_call = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                .await
        })
    };
    wait_for_marker(&seen.join("1"), Duration::from_secs(2)).await;

    service.close(&id).await.unwrap();

    let result = pending_call.await.unwrap();
    assert!(
        matches!(result, Err(WorkerError::Crashed { .. })),
        "a call still pending on a generation that just closed must be failed, not left hanging: {result:?}"
    );
}

#[tokio::test]
async fn restart_during_a_start_timeout_spawns_exactly_one_fresh_worker() {
    let dir = TempDir::new("timeout-restart");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    let trap_marker = dir.path().join("trapped");
    write_script(
        &script,
        "#!/bin/sh\n\
n=$(( $(wc -l < \"$COUNTER_FILE\" 2>/dev/null || echo 0) + 1 ))\n\
echo spawn >> \"$COUNTER_FILE\"\n\
if [ \"$n\" -eq 1 ]; then\n\
  trap 'sleep 0.3; exit 0' TERM\n\
  echo trapped >> \"$TRAP_MARKER\"\n\
  while true; do sleep 1; done\n\
else\n\
  cat \"$READY_FRAME\"\n\
  cat >/dev/null\n\
fi\n",
    );
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        // Real margin: a loaded machine must still have room for the
        // healthy second worker (gen 2) to become ready well inside this.
        start_timeout: Duration::from_secs(1),
        kill_grace: Duration::from_secs(2),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
        ("TRAP_MARKER", &trap_marker.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for_marker(&trap_marker, Duration::from_secs(5)).await;

    // Wait for the start-timeout escalation to actually begin before
    // racing restart() against it.
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Starting { detail, .. } if detail.contains("stopping")),
        Duration::from_secs(5),
    )
    .await;

    service.restart(&id).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2,
        "exactly one fresh worker, no overlap with the timed-out one"
    );
}

#[tokio::test]
async fn open_during_a_start_timeout_does_not_duplicate_the_worker() {
    let dir = TempDir::new("timeout-open");
    let script = dir.path().join("worker.sh");
    let counter = dir.path().join("count");
    let trap_marker = dir.path().join("trapped");
    write_script(
        &script,
        "#!/bin/sh\n\
echo spawn >> \"$COUNTER_FILE\"\n\
trap 'sleep 0.3; exit 0' TERM\n\
echo trapped >> \"$TRAP_MARKER\"\n\
while true; do sleep 1; done\n",
    );
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        // Real margin: a loaded machine must still have room to observe
        // the escalation before the race below.
        start_timeout: Duration::from_secs(1),
        kill_grace: Duration::from_secs(2),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("COUNTER_FILE", &counter.display().to_string()),
        ("TRAP_MARKER", &trap_marker.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
    let id = service.open(root.clone(), OpenMode::Default).await.unwrap();
    wait_for_marker(&trap_marker, Duration::from_secs(5)).await;

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Starting { detail, .. } if detail.contains("stopping")),
        Duration::from_secs(5),
    )
    .await;

    // open() during the timeout escalation must be a prompt no-op, not a
    // second spawn racing the one already tearing down.
    let id2 = tokio::time::timeout(
        Duration::from_millis(200),
        service.open(root, OpenMode::Default),
    )
    .await
    .expect("open must not block on an unrelated timeout escalation")
    .unwrap();
    assert_eq!(id2, id);

    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    assert!(
        matches!(&state, ProjectState::Failed { failure } if failure.kind == StartFailureKind::Timeout),
        "{state:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1,
        "open() racing the timeout must never duplicate the worker"
    );
}

#[tokio::test]
async fn forget_during_a_start_timeout_removes_the_entry_once_confirmed() {
    let dir = TempDir::new("timeout-forget");
    let script = dir.path().join("worker.sh");
    let trap_marker = dir.path().join("trapped");
    write_script(
        &script,
        "#!/bin/sh\n\
trap 'sleep 0.3; exit 0' TERM\n\
echo trapped >> \"$TRAP_MARKER\"\n\
while true; do sleep 1; done\n",
    );
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        // Real margin: a loaded machine must still have room to observe
        // the escalation before forget() races in.
        start_timeout: Duration::from_secs(1),
        kill_grace: Duration::from_secs(2),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[(
        "TRAP_MARKER",
        &trap_marker.display().to_string(),
    )]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for_marker(&trap_marker, Duration::from_secs(5)).await;

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Starting { detail, .. } if detail.contains("stopping")),
        Duration::from_secs(5),
    )
    .await;

    service.forget(&id).await.unwrap();
    assert!(
        service.watch().borrow().iter().all(|s| s.id != id),
        "forget must remove the entry once the run actually ended"
    );
}

#[tokio::test]
async fn a_launcher_that_ignores_term_after_a_start_timeout_is_killed() {
    let dir = TempDir::new("timeout-ignore-term");
    let script = dir.path().join("worker.sh");
    write_script(
        &script,
        "#!/bin/sh\ntrap '' TERM\nwhile true; do sleep 1; done\n",
    );
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        start_timeout: Duration::from_millis(50),
        kill_grace: Duration::from_millis(100),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    assert!(
        matches!(&state, ProjectState::Failed { failure } if failure.kind == StartFailureKind::Timeout),
        "{state:?}"
    );
}

#[tokio::test]
async fn forget_arriving_while_a_restart_waits_leaves_no_worker_and_removes_the_entry() {
    let dir = TempDir::new("restart-then-forget");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'exit 0' TERM\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(500),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let restart_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.restart(&id).await })
    };
    // Let restart()'s synchronous claim (setting `pending_restart`) run
    // before forget() races in; a deterministic scheduling point, not a
    // timing guess.
    tokio::task::yield_now().await;

    service.forget(&id).await.unwrap();
    let _ = restart_handle.await;

    assert!(
        service.watch().borrow().iter().all(|s| s.id != id),
        "forget's later request must win: no worker must remain and the entry must be removed"
    );
}

#[tokio::test]
async fn close_arriving_while_a_restart_waits_ends_closed_with_no_worker() {
    let dir = TempDir::new("restart-then-close");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'exit 0' TERM\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(500),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let restart_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.restart(&id).await })
    };
    tokio::task::yield_now().await;

    service.close(&id).await.unwrap();
    let _ = restart_handle.await;

    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(state, ProjectState::Closed));
}

#[tokio::test]
async fn a_close_landing_during_the_crash_decision_ends_closed() {
    let dir = TempDir::new("close-during-crash");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    // Crashes (exit 1, otherwise auto-restarted) almost immediately, but
    // leaves an orphan holding stdout open for ~1s - a real window in
    // which to land close() before end_run (which decides crash-restart
    // vs. honoring the close) actually runs.
    write_script(
        &script,
        "#!/bin/sh\necho spawn >> \"$COUNTER_FILE\"\ncat \"$READY_FRAME\"\nsleep 1 &\nexit 1\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    service.close(&id).await.unwrap();

    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Closed),
        Duration::from_secs(5),
    )
    .await;
    assert!(
        matches!(state, ProjectState::Closed),
        "a close landing during the crash decision must end Closed, not auto-restarted"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1,
        "a crash restart winning over the close would spawn a second worker"
    );
}

#[tokio::test]
async fn close_with_a_descendant_holding_stdout_open_returns_ok_promptly() {
    let dir = TempDir::new("close-descendant");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    write_script(
        &script,
        "#!/bin/sh\ntrap 'exit 0' TERM\ncat \"$READY_FRAME\"\nsleep 5 &\nwait $!\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(500),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[("READY_FRAME", &ready.display().to_string())]));
    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    tokio::time::timeout(Duration::from_secs(2), service.close(&id))
        .await
        .expect("close must not block on a descendant holding stdout open")
        .unwrap();
}

#[tokio::test]
async fn a_call_and_ready_on_a_failed_project_spawn_nothing() {
    let dir = TempDir::new("failed-no-respawn");
    let script = dir.path().join("launcher.sh");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\necho spawn >> \"$COUNTER_FILE\"\nexit 3\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let service =
        ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
    service.set_client_env(env_with(&[(
        "COUNTER_FILE",
        &counter.display().to_string(),
    )]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(state, ProjectState::Failed { .. }));
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1
    );

    let result = service
        .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
        .await;
    assert!(
        matches!(result, Err(WorkerError::Crashed { .. })),
        "{result:?}"
    );

    let ready_result = service.ready(&id).await;
    assert!(
        matches!(ready_result, Err(WorkerError::Crashed { .. })),
        "{ready_result:?}"
    );

    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1,
        "neither a call nor ready() must have spawned a worker on a Failed project"
    );
}

#[tokio::test]
async fn restart_racing_an_ending_close_still_starts_exactly_one_worker_with_the_kept_jail_mode() {
    let dir = TempDir::new("restart-vs-close");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    write_script(
        &script,
        "#!/bin/sh\necho spawn >> \"$COUNTER_FILE\"\ntrap 'exit 0' TERM\ncat \"$READY_FRAME\"\ncat >/dev/null\n",
    );
    // Config-default jail is enabled; this project is opened unjailed, so
    // the restart's kept jail mode (false) is distinguishable from the
    // config default (true) in the final summary.
    let settings = settings_for(&script, Path::new("/bin/true"), true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(500),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
    ]));

    let root = project_root(dir.path(), false);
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

    let close_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.close(&id).await })
    };
    // Let close()'s synchronous claim land first, so restart() is
    // provably the later request and must win.
    tokio::task::yield_now().await;
    let restart_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.restart(&id).await })
    };

    let _ = close_handle.await.unwrap();
    let _ = restart_handle.await.unwrap();

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2,
        "exactly one restart, one fresh generation"
    );
    let summary = service
        .watch()
        .borrow()
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .unwrap();
    assert!(
        !summary.jailed,
        "the restart's jail mode must win over both the config default and the racing close"
    );
}

#[tokio::test]
async fn a_call_arriving_while_a_starting_generation_is_closed_succeeds_on_the_next_one() {
    let dir = TempDir::new("close-while-starting");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    let responses = dir.path().join("responses");
    let seen = dir.path().join("seen");
    std::fs::create_dir_all(&seen).unwrap();
    write_numbered_response(&responses, 1, WorkerResponse::Context { files: Vec::new() });
    write_script(
        &script,
        &format!(
            "#!/bin/sh\n\
n=$(( $(wc -l < \"$COUNTER_FILE\" 2>/dev/null || echo 0) + 1 ))\n\
echo spawn >> \"$COUNTER_FILE\"\n\
if [ \"$n\" -eq 1 ]; then\n\
  cat >/dev/null\n\
else\n\
{}\n\
fi\n",
            &responsive_worker_script()["#!/bin/sh\n".len()..]
        ),
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(200),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
        ("RESPONSES_DIR", &responses.display().to_string()),
        ("REQUEST_SEEN_DIR", &seen.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Starting { .. }),
        Duration::from_secs(5),
    )
    .await;

    let close_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move { service.close(&id).await })
    };
    // Let close()'s synchronous claim (setting `closing`) land before the
    // call is admitted, so it is provably arriving while this generation
    // is closed, not racing ahead of it.
    tokio::task::yield_now().await;

    let call_handle = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                .await
        })
    };

    close_handle.await.unwrap().unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), call_handle)
        .await
        .expect("the call must resolve on the fresh generation, not hang")
        .unwrap();
    assert_eq!(result, Ok(WorkerResponse::Context { files: Vec::new() }));
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2,
        "the first (closed) generation plus exactly one fresh one"
    );
}

#[tokio::test]
async fn a_ready_worker_that_sends_an_undecodable_frame_is_killed_and_restarted_once() {
    let dir = TempDir::new("undecodable-frame");
    let script = dir.path().join("worker.sh");
    let ready = ready_frame_file(dir.path(), "ready.bin");
    let counter = dir.path().join("count");
    let trap_marker = dir.path().join("trapped");
    let seen = dir.path().join("seen");
    // A length prefix of 5 followed by 5 bytes that are not valid JSON:
    // `read_frame` reads the full frame but fails to deserialize it,
    // exactly like `ready_frame_file`'s own hand-built wire bytes, so the
    // real frame data is written via `cat` (a real flush), never through a
    // shell builtin whose buffering to a pipe is not guaranteed.
    let garbage = dir.path().join("garbage.bin");
    std::fs::write(&garbage, b"\x00\x00\x00\x05AAAAA").unwrap();
    write_script(
        &script,
        "#!/bin/sh\n\
n=$(( $(wc -l < \"$COUNTER_FILE\" 2>/dev/null || echo 0) + 1 ))\n\
echo spawn >> \"$COUNTER_FILE\"\n\
if [ \"$n\" -eq 1 ]; then\n\
  trap '' TERM\n\
  cat \"$READY_FRAME\"\n\
  echo trapped >> \"$TRAP_MARKER\"\n\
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
    if grep -aq '\"type\":\"request\"' \"$payload\"; then\n\
      rm -f \"$payload\"\n\
      break\n\
    fi\n\
    rm -f \"$payload\"\n\
  done\n\
  touch \"$SEEN\"\n\
  cat \"$GARBAGE_FRAME\"\n\
  while true; do sleep 1; done\n\
else\n\
  cat \"$READY_FRAME\"\n\
  cat >/dev/null\n\
fi\n",
    );
    let settings = settings_for(Path::new("/bin/true"), &script, true);
    let limits = Limits {
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(200),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[
        ("READY_FRAME", &ready.display().to_string()),
        ("COUNTER_FILE", &counter.display().to_string()),
        ("TRAP_MARKER", &trap_marker.display().to_string()),
        ("SEEN", &seen.display().to_string()),
        ("GARBAGE_FRAME", &garbage.display().to_string()),
    ]));

    let root = project_root(dir.path(), true);
    let id = service.open(root, OpenMode::Default).await.unwrap();
    wait_for_marker(&trap_marker, Duration::from_secs(5)).await;
    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;

    let pending_call = {
        let service = service.clone();
        let id = id.clone();
        tokio::spawn(async move {
            service
                .worker(&id, WorkerRequest::Context, None, CancellationToken::new())
                .await
        })
    };
    wait_for_marker(&seen, Duration::from_secs(2)).await;

    let result = tokio::time::timeout(Duration::from_secs(10), pending_call)
        .await
        .expect("the pending call must get an error, not hang forever")
        .unwrap();
    assert!(
        matches!(result, Err(WorkerError::Crashed { .. })),
        "{result:?}"
    );

    wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Ready),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2,
        "the crash restart policy must produce exactly one new worker"
    );
}

#[tokio::test]
async fn a_worker_closing_stdout_before_ready_ends_well_before_a_long_start_timeout() {
    let dir = TempDir::new("stdout-closed-before-ready");
    let script = dir.path().join("worker.sh");
    write_script(
        &script,
        "#!/bin/sh\nexec 1>&-\nwhile true; do sleep 1; done\n",
    );
    let settings = settings_for(&script, Path::new("/bin/true"), false);
    let limits = Limits {
        start_timeout: Duration::from_secs(10),
        stop_grace: Duration::from_millis(20),
        kill_grace: Duration::from_millis(100),
        require_nix_store: false,
        ..Limits::default()
    };
    let service = ProjectService::with_limits(settings, test_paths(dir.path()), limits).unwrap();
    service.set_client_env(env_with(&[]));

    let root = project_root(dir.path(), false);
    let id = service.open(root, OpenMode::Default).await.unwrap();

    let state = wait_for(
        service.watch(),
        &id,
        |s| matches!(s, ProjectState::Failed { .. }),
        Duration::from_secs(8),
    )
    .await;
    assert!(
        matches!(&state, ProjectState::Failed { failure } if failure.kind == StartFailureKind::WorkerCrashed),
        "a worker that never sent a frame and stayed alive must still be torn down promptly: {state:?}"
    );
}

#[tokio::test]
async fn a_worker_exiting_right_after_a_last_stderr_line_always_reports_it() {
    for _ in 0..20 {
        let dir = TempDir::new("last-stderr-line");
        let script = dir.path().join("worker.sh");
        write_script(&script, "#!/bin/sh\necho 'the real reason' 1>&2\nexit 3\n");
        let settings = settings_for(&script, Path::new("/bin/true"), false);
        let service =
            ProjectService::with_limits(settings, test_paths(dir.path()), fast_limits()).unwrap();
        service.set_client_env(env_with(&[]));

        let root = project_root(dir.path(), false);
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
                assert_eq!(failure.message, "the real reason");
            }
            other => panic!("{other:?}"),
        }
    }
}
