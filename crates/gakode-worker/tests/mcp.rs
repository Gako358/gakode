//! Exercises `McpPool` against the `fake_mcp_server` fixture: parallel calls, progress,
//! cancellation, reconnect, late startup and process lifetime, from IF-10.
mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use gakode_worker::mcp::{CallEvent, McpPool, McpTarget};
use serde_json::json;
use support::TempDir;
use tokio_util::sync::CancellationToken;

const OUTPUT_BYTES: usize = 50_000;

fn fake_server_bin() -> String {
    env!("CARGO_BIN_EXE_fake_mcp_server").to_string()
}

fn spawn_target(env: BTreeMap<String, String>) -> BTreeMap<String, McpTarget> {
    let mut targets = BTreeMap::new();
    targets.insert(
        "fake".to_string(),
        McpTarget::Spawn {
            command: vec![fake_server_bin()],
            env,
        },
    );
    targets
}

#[tokio::test]
async fn parallel_calls_share_one_connection() {
    let (pool, status, _late) =
        McpPool::connect_all(spawn_target(BTreeMap::new()), OUTPUT_BYTES).await;
    assert!(
        status.iter().all(|s| s.ok),
        "{:?}",
        status.iter().map(|s| &s.message).collect::<Vec<_>>()
    );

    let started = tokio::time::Instant::now();
    let (a, b) = tokio::join!(
        pool.call(
            "fake__slow",
            json!({"ms": 300}),
            "call-a",
            CancellationToken::new()
        ),
        pool.call(
            "fake__slow",
            json!({"ms": 300}),
            "call-b",
            CancellationToken::new()
        ),
    );
    assert!(
        started.elapsed() < Duration::from_millis(550),
        "calls were serialized: {:?}",
        started.elapsed()
    );
    for event in [a, b] {
        match event {
            Some(CallEvent::Result(Ok(result))) => {
                assert_eq!(result.status, gakode_contracts::ToolStatus::Ok)
            }
            other => panic!("expected an Ok result, got {}", matches_label(&other)),
        }
    }
}

#[tokio::test]
async fn progress_resets_the_idle_timeout() {
    let (pool, _status, _late) = McpPool::connect_all_with_timeouts(
        spawn_target(BTreeMap::new()),
        Duration::from_millis(300),
        Duration::from_secs(5),
        Duration::from_secs(5),
        OUTPUT_BYTES,
    )
    .await;

    // Six progress notifications 150ms apart: each one resets the 300ms idle timer, so
    // the ~900ms call must not be cut even though it outlives one idle window.
    let event = pool
        .call(
            "fake__progress",
            json!({"steps": 6, "interval_ms": 150}),
            "call-progress",
            CancellationToken::new(),
        )
        .await;
    match event {
        Some(CallEvent::Result(Ok(result))) => {
            assert_eq!(result.status, gakode_contracts::ToolStatus::Ok)
        }
        other => panic!("expected an Ok result, got {}", matches_label(&other)),
    }
}

/// Idle progress resets the idle timer per *call*, via rmcp's own per-request progress
/// token (`PeerRequestOptions::reset_timeout_on_progress`), not per connection: a
/// second, silent call on the same connection still times out on its own schedule
/// even while the first call's progress is landing.
#[tokio::test]
async fn idle_progress_is_tracked_per_call_not_per_connection() {
    let (pool, _status, _late) = McpPool::connect_all_with_timeouts(
        spawn_target(BTreeMap::new()),
        Duration::from_millis(200),
        Duration::from_secs(5),
        Duration::from_secs(5),
        OUTPUT_BYTES,
    )
    .await;

    let (noisy, quiet) = tokio::join!(
        pool.call(
            "fake__progress",
            json!({"steps": 6, "interval_ms": 80}),
            "noisy",
            CancellationToken::new()
        ),
        pool.call(
            "fake__slow",
            json!({"ms": 500}),
            "quiet",
            CancellationToken::new()
        ),
    );
    match noisy {
        Some(CallEvent::Result(Ok(result))) => {
            assert_eq!(result.status, gakode_contracts::ToolStatus::Ok)
        }
        other => panic!(
            "expected the noisy call to succeed, got {}",
            matches_label(&other)
        ),
    }
    match quiet {
        Some(CallEvent::Result(Err(gakode_contracts::WorkerError::Timeout))) => {}
        other => panic!(
            "expected the quiet call to time out on its own, got {}",
            matches_label(&other)
        ),
    }
}

/// `Cancel` answers within 3s even when the MCP server ignores it (the `hang` tool
/// never checks for cancellation), and the worker still sends the MCP
/// `notifications/cancelled` so a cooperative server could stop early.
#[tokio::test]
async fn cancel_answers_quickly_and_notifies_the_server() {
    let dir = TempDir::new("mcp-cancel");
    let marker = dir.path().join("cancelled");
    let mut env = BTreeMap::new();
    env.insert(
        "GAKODE_TEST_CANCEL_MARKER".to_string(),
        marker.display().to_string(),
    );
    let (pool, status, _late) = McpPool::connect_all(spawn_target(env), OUTPUT_BYTES).await;
    assert!(status.iter().all(|s| s.ok));

    let cancel = CancellationToken::new();
    let cancel_after = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel_after.cancel();
    });

    let started = tokio::time::Instant::now();
    let event = pool
        .call("fake__hang", json!({}), "hang-call", cancel)
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "did not answer within 3s: {:?}",
        started.elapsed()
    );
    assert!(matches!(
        event,
        Some(CallEvent::Result(Err(
            gakode_contracts::WorkerError::Cancelled
        )))
    ));

    for _ in 0..50 {
        if marker.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the server never saw a notifications/cancelled for the hung call");
}

/// Unjailed MCP servers are spawned with their configured environment.
#[tokio::test]
async fn unjailed_mcp_server_gets_its_configured_env() {
    let mut env = BTreeMap::new();
    env.insert("GAKODE_FAKE_VALUE".to_string(), "from-config".to_string());
    let (pool, status, _late) = McpPool::connect_all(spawn_target(env), OUTPUT_BYTES).await;
    assert!(status.iter().all(|s| s.ok));

    let event = pool
        .call(
            "fake__env",
            json!({"name": "GAKODE_FAKE_VALUE"}),
            "env-call",
            CancellationToken::new(),
        )
        .await;
    match event {
        Some(CallEvent::Result(Ok(result))) => {
            assert_eq!(
                result.content,
                vec![gakode_contracts::ToolContent::Text {
                    text: "from-config".to_string()
                }]
            );
        }
        other => panic!("expected an Ok result, got {}", matches_label(&other)),
    }
}

/// An unjailed MCP server's process ends when the pool (and so the worker owning it)
/// is dropped, instead of being left running.
#[tokio::test]
async fn unjailed_mcp_server_ends_with_the_pool() {
    let dir = TempDir::new("mcp-pidfile");
    let pidfile = dir.path().join("pid");
    let mut env = BTreeMap::new();
    env.insert(
        "GAKODE_TEST_PIDFILE".to_string(),
        pidfile.display().to_string(),
    );
    let pool = {
        let (pool, status, _late) = McpPool::connect_all(spawn_target(env), OUTPUT_BYTES).await;
        assert!(status.iter().all(|s| s.ok));
        pool
    };

    let pid: u32 = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the fake server never wrote its pid");

    drop(pool);

    for _ in 0..100 {
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("mcp child process {pid} is still running after the pool was dropped");
}

#[tokio::test]
async fn socket_drop_triggers_one_reconnect() {
    let dir = TempDir::new("mcp-socket");
    let socket = dir.path().join("fake.sock");
    let mut server = spawn_socket_server(&socket).await;

    let mut targets = BTreeMap::new();
    targets.insert(
        "fake".to_string(),
        McpTarget::Socket {
            path: socket.clone(),
        },
    );
    let (pool, status, _late) = McpPool::connect_all(targets, OUTPUT_BYTES).await;
    assert!(status.iter().all(|s| s.ok));

    let first = pool
        .call(
            "fake__echo",
            json!({"text": "one"}),
            "c1",
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(first, Some(CallEvent::Result(Ok(_)))));

    kill_and_wait(&mut server).await;
    std::fs::remove_file(&socket).expect("remove stale socket");
    let mut replacement = spawn_socket_server(&socket).await;

    let second = pool
        .call(
            "fake__echo",
            json!({"text": "two"}),
            "c2",
            CancellationToken::new(),
        )
        .await;
    match second {
        Some(CallEvent::Reconnected {
            result: Ok(result),
            notice,
            ..
        }) => {
            assert_eq!(result.status, gakode_contracts::ToolStatus::Ok);
            assert!(notice.contains("reconnected"));
            assert!(
                notice.contains("lost"),
                "notice does not say messages are lost: {notice}"
            );
        }
        other => panic!(
            "expected a Reconnected event, got {}",
            matches_label(&other)
        ),
    }

    replacement.kill().await.ok();
}

/// "After a drop reconnect once" is once *per drop*: a later, separate drop of the
/// now-healthy reconnected connection gets its own one-time reconnect too, not a
/// permanent "already used my one reconnect" refusal.
#[tokio::test]
async fn a_second_later_drop_reconnects_again() {
    let dir = TempDir::new("mcp-socket-twice");
    let socket = dir.path().join("fake.sock");
    let mut first = spawn_socket_server(&socket).await;

    let mut targets = BTreeMap::new();
    targets.insert(
        "fake".to_string(),
        McpTarget::Socket {
            path: socket.clone(),
        },
    );
    let (pool, status, _late) = McpPool::connect_all(targets, OUTPUT_BYTES).await;
    assert!(status.iter().all(|s| s.ok));

    assert!(matches!(
        pool.call(
            "fake__echo",
            json!({"text": "one"}),
            "c1",
            CancellationToken::new()
        )
        .await,
        Some(CallEvent::Result(Ok(_)))
    ));

    kill_and_wait(&mut first).await;
    std::fs::remove_file(&socket).expect("remove stale socket");
    let mut second = spawn_socket_server(&socket).await;
    assert!(matches!(
        pool.call(
            "fake__echo",
            json!({"text": "two"}),
            "c2",
            CancellationToken::new()
        )
        .await,
        Some(CallEvent::Reconnected { result: Ok(_), .. })
    ));

    kill_and_wait(&mut second).await;
    std::fs::remove_file(&socket).expect("remove stale socket");
    let mut third = spawn_socket_server(&socket).await;
    match pool
        .call(
            "fake__echo",
            json!({"text": "three"}),
            "c3",
            CancellationToken::new(),
        )
        .await
    {
        Some(CallEvent::Reconnected {
            result: Ok(result), ..
        }) => assert_eq!(result.status, gakode_contracts::ToolStatus::Ok),
        other => panic!(
            "the second drop did not get its own reconnect: {}",
            matches_label(&other)
        ),
    }

    third.kill().await.ok();
}

/// A server that only finishes connecting after the startup window still joins the
/// pool, announced through the late-arrival signal, instead of being lost forever.
#[tokio::test]
async fn a_server_answering_after_startup_is_added_later() {
    let mut targets = BTreeMap::new();
    targets.insert(
        "fake".to_string(),
        McpTarget::Spawn {
            command: vec![
                "sh".to_string(),
                "-c".to_string(),
                format!("sleep 0.2 && exec {}", fake_server_bin()),
            ],
            env: BTreeMap::new(),
        },
    );
    let (pool, status, mut late_rx) = McpPool::connect_all_with_timeouts(
        targets,
        Duration::from_secs(120),
        Duration::from_secs(1800),
        Duration::from_millis(50),
        OUTPUT_BYTES,
    )
    .await;
    assert!(
        status.is_empty(),
        "the slow server should not have answered within the startup window: {status:?}"
    );
    assert!(pool.all_tools().await.is_empty());

    tokio::time::timeout(Duration::from_secs(5), late_rx.recv())
        .await
        .expect("no late-arrival signal")
        .expect("channel closed");

    let tools = pool.all_tools().await;
    assert!(
        tools.iter().any(|t| t.name == "fake__echo"),
        "late tools: {tools:?}"
    );
}

async fn spawn_socket_server(socket: &std::path::Path) -> tokio::process::Child {
    let mut server = tokio::process::Command::new(fake_server_bin())
        .arg("--socket")
        .arg(socket)
        .spawn()
        .expect("spawn fake server");
    wait_for_socket(socket).await;
    let _ = &mut server;
    server
}

async fn kill_and_wait(child: &mut tokio::process::Child) {
    child.kill().await.expect("kill fake server");
    let _ = child.wait().await;
}

async fn wait_for_socket(path: &std::path::Path) {
    for _ in 0..100 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("socket {path:?} never appeared");
}

fn matches_label(event: &Option<CallEvent>) -> String {
    match event {
        None => "None".to_string(),
        Some(CallEvent::Result(Err(e))) => format!("Result(Err({e:?}))"),
        Some(CallEvent::Result(Ok(_))) => "Result(Ok(_))".to_string(),
        Some(CallEvent::Reconnected { result, notice, .. }) => {
            format!("Reconnected({result:?}, {notice})")
        }
    }
}
