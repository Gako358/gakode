//! IF-10 loop against real `Tools`/`Exec`, driven over an in-memory duplex pipe.
mod support;

use std::collections::BTreeMap;

use gakode_contracts::{
    FromWorker, PROTOCOL, ToWorker, ToolCall, ToolStatus, WorkerError, WorkerInit, WorkerRequest,
    WorkerResponse,
};
use gakode_core::config::McpServerDef;
use gakode_core::{CallId, ChatId, ProjectId, read_frame, write_frame};
use gakode_worker::config::Args;
use serde_json::json;
use support::TempDir;

fn fake_server_bin() -> String {
    env!("CARGO_BIN_EXE_fake_mcp_server").to_string()
}

fn init_for(
    root: std::path::PathBuf,
    protocol: u32,
    mcp: BTreeMap<String, McpServerDef>,
    output_bytes: usize,
) -> ToWorker {
    ToWorker::Init {
        init: WorkerInit {
            protocol,
            project: ProjectId::from_root(&root),
            root,
            jailed: false,
            hooks: BTreeMap::new(),
            mcp,
            output_bytes,
        },
    }
}

async fn start(
    root: std::path::PathBuf,
) -> (
    impl tokio::io::AsyncRead + Unpin,
    impl tokio::io::AsyncWrite + Unpin,
) {
    let (client_side, worker_side) = tokio::io::duplex(1 << 16);
    let (worker_read, worker_write) = tokio::io::split(worker_side);
    tokio::spawn(gakode_worker::serve(
        worker_read,
        worker_write,
        Args::default(),
    ));
    let (client_read, mut client_write) = tokio::io::split(client_side);
    write_frame(
        &mut client_write,
        &init_for(root, PROTOCOL, BTreeMap::new(), 50_000),
    )
    .await
    .unwrap();
    (client_read, client_write)
}

#[tokio::test]
async fn init_answers_with_ready() {
    let dir = TempDir::new("ready");
    let (mut read, _write) = start(dir.path().to_path_buf()).await;
    let message = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();
    let FromWorker::Ready { ready } = message else {
        panic!("expected Ready")
    };
    assert_eq!(ready.protocol, PROTOCOL);
    assert!(ready.tools.iter().any(|t| t.name == "gakode__read_file"));
    assert!(
        ready
            .tools
            .iter()
            .any(|t| t.name == "gakode__shell_command")
    );
}

#[tokio::test]
async fn read_file_round_trips() {
    let dir = TempDir::new("read-file");
    std::fs::write(dir.path().join("a.txt"), "hello worker").unwrap();
    let (mut read, mut write) = start(dir.path().to_path_buf()).await;
    let _ready = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();

    write_frame(
        &mut write,
        &ToWorker::Request {
            id: 1,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: "gakode__read_file".into(),
                    args: json!({"path": "a.txt"}),
                },
                confine: true,
            },
        },
    )
    .await
    .unwrap();

    let message = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();
    let FromWorker::Response { id, response } = message else {
        panic!("expected Response, got {message:?}")
    };
    assert_eq!(id, 1);
    let WorkerResponse::Tool { result } = response else {
        panic!("expected Tool response")
    };
    assert_eq!(result.status, ToolStatus::Ok);
}

#[tokio::test]
async fn unknown_tool_is_invalid() {
    let dir = TempDir::new("unknown-tool");
    let (mut read, mut write) = start(dir.path().to_path_buf()).await;
    let _ready = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();

    write_frame(
        &mut write,
        &ToWorker::Request {
            id: 7,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: "nope".into(),
                    args: json!({}),
                },
                confine: false,
            },
        },
    )
    .await
    .unwrap();

    let message = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();
    let FromWorker::Error { id, .. } = message else {
        panic!("expected Error, got {message:?}")
    };
    assert_eq!(id, 7);
}

#[tokio::test]
async fn stdin_eof_ends_the_program() {
    let dir = TempDir::new("eof");
    let (client_side, worker_side) = tokio::io::duplex(1 << 16);
    let (worker_read, worker_write) = tokio::io::split(worker_side);
    let handle = tokio::spawn(gakode_worker::serve(
        worker_read,
        worker_write,
        Args::default(),
    ));
    let (mut client_read, mut client_write) = tokio::io::split(client_side);
    write_frame(
        &mut client_write,
        &init_for(dir.path().to_path_buf(), PROTOCOL, BTreeMap::new(), 50_000),
    )
    .await
    .unwrap();
    let _ready = read_frame::<FromWorker, _>(&mut client_read)
        .await
        .unwrap()
        .unwrap();

    tokio::io::AsyncWriteExt::shutdown(&mut client_write)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// Unjailed agent commands run through POSIX `bash`, not the user's (possibly
/// non-POSIX, e.g. fish) login shell: inline variable assignment (`FOO=bar`) is valid
/// POSIX shell syntax that fish specifically rejects, so this only passes under bash.
#[tokio::test]
async fn shell_command_uses_posix_bash_not_the_login_shell() {
    let dir = TempDir::new("posix-shell");
    let (mut read, mut write) = start(dir.path().to_path_buf()).await;
    let _ready = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();

    write_frame(
        &mut write,
        &ToWorker::Request {
            id: 1,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: "gakode__shell_command".into(),
                    args: json!({"command": "FOO=bar; echo $FOO"}),
                },
                confine: false,
            },
        },
    )
    .await
    .unwrap();

    let message = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();
    let FromWorker::Response {
        id: 1,
        response: WorkerResponse::Tool { result },
    } = message
    else {
        panic!("expected a Tool response, got {message:?}")
    };
    assert_eq!(result.status, ToolStatus::Ok, "{result:?}");
    let gakode_contracts::ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text content")
    };
    assert!(
        text.contains("bar"),
        "POSIX inline assignment did not work, got: {text}"
    );
}

/// A wrong protocol number in `Init` is refused with a clear message instead of being
/// silently accepted or crashing; the worker then ends on its own.
#[tokio::test]
async fn wrong_protocol_is_refused_with_a_clear_message() {
    let dir = TempDir::new("bad-protocol");
    let (client_side, worker_side) = tokio::io::duplex(1 << 16);
    let (worker_read, worker_write) = tokio::io::split(worker_side);
    let handle = tokio::spawn(gakode_worker::serve(
        worker_read,
        worker_write,
        Args::default(),
    ));
    let (mut client_read, mut client_write) = tokio::io::split(client_side);
    write_frame(
        &mut client_write,
        &init_for(
            dir.path().to_path_buf(),
            PROTOCOL + 1,
            BTreeMap::new(),
            50_000,
        ),
    )
    .await
    .unwrap();

    let message = read_frame::<FromWorker, _>(&mut client_read)
        .await
        .unwrap()
        .unwrap();
    let FromWorker::Error { id, error } = message else {
        panic!("expected a refusal Error, got {message:?}")
    };
    assert_eq!(id, 0);
    let WorkerError::Invalid { message } = error else {
        panic!("expected Invalid, got {error:?}")
    };
    assert!(
        message.contains("protocol"),
        "not a clear message: {message}"
    );

    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// A panic while handling one request answers that request (`Crashed`) and does not
/// end the worker: a second, unrelated request on the same connection still works.
#[tokio::test]
async fn a_panic_in_one_request_does_not_end_the_worker() {
    let dir = TempDir::new("panic-isolated");
    std::fs::write(dir.path().join("a.txt"), "still alive").unwrap();
    let (mut read, mut write) = start(dir.path().to_path_buf()).await;
    let _ready = read_frame::<FromWorker, _>(&mut read)
        .await
        .unwrap()
        .unwrap();

    write_frame(
        &mut write,
        &ToWorker::Request {
            id: 1,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: gakode_worker::TEST_PANIC_TOOL.into(),
                    args: json!({}),
                },
                confine: false,
            },
        },
    )
    .await
    .unwrap();
    write_frame(
        &mut write,
        &ToWorker::Request {
            id: 2,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: "gakode__read_file".into(),
                    args: json!({"path": "a.txt"}),
                },
                confine: true,
            },
        },
    )
    .await
    .unwrap();

    let mut saw_crash = false;
    let mut saw_ok = false;
    for _ in 0..2 {
        let message = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            read_frame::<FromWorker, _>(&mut read),
        )
        .await
        .expect("worker is still answering")
        .unwrap()
        .unwrap();
        match message {
            FromWorker::Error {
                id: 1,
                error: WorkerError::Crashed { .. },
            } => saw_crash = true,
            FromWorker::Response {
                id: 2,
                response: WorkerResponse::Tool { result },
            } => {
                assert_eq!(result.status, ToolStatus::Ok);
                saw_ok = true;
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }
    assert!(
        saw_crash,
        "the panicking request did not get a Crashed answer"
    );
    assert!(saw_ok, "the worker stopped answering after the panic");
}

/// A tool result too large to fit a frame is replaced with an `Error` before it is
/// sent, instead of silently killing the writer (and so every other in-flight and
/// future request on the connection).
#[tokio::test]
async fn an_oversized_frame_is_cut_before_it_is_sent() {
    let dir = TempDir::new("oversized");
    std::fs::write(dir.path().join("a.txt"), "still here").unwrap();
    let (client_side, worker_side) = tokio::io::duplex(1 << 16);
    let (worker_read, worker_write) = tokio::io::split(worker_side);
    tokio::spawn(gakode_worker::serve(
        worker_read,
        worker_write,
        Args::default(),
    ));
    let (mut client_read, mut client_write) = tokio::io::split(client_side);

    let mut mcp = BTreeMap::new();
    mcp.insert(
        "fake".to_string(),
        McpServerDef {
            command: vec![fake_server_bin()],
            env: BTreeMap::new(),
        },
    );
    // Larger than MAX_FRAME, so the worker's own output-bytes truncation does not
    // shrink the MCP result first: this exercises the writer's own last-resort cut.
    let output_bytes = gakode_core::MAX_FRAME + 10_000_000;
    write_frame(
        &mut client_write,
        &init_for(dir.path().to_path_buf(), PROTOCOL, mcp, output_bytes),
    )
    .await
    .unwrap();
    let _ready = read_frame::<FromWorker, _>(&mut client_read)
        .await
        .unwrap()
        .unwrap();

    write_frame(
        &mut client_write,
        &ToWorker::Request {
            id: 1,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: "fake__huge".into(),
                    args: json!({"bytes": gakode_core::MAX_FRAME + 1_000_000}),
                },
                confine: false,
            },
        },
    )
    .await
    .unwrap();

    let message = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        read_frame::<FromWorker, _>(&mut client_read),
    )
    .await
    .expect("the worker answered the oversized request")
    .unwrap()
    .unwrap();
    let FromWorker::Error {
        id: 1,
        error: WorkerError::Crashed { message },
    } = message
    else {
        panic!("expected a Crashed fallback for the oversized result, got {message:?}")
    };
    assert!(
        message.contains("too large"),
        "not a clear message: {message}"
    );

    // The writer must still be alive: a normal request right after still works.
    write_frame(
        &mut client_write,
        &ToWorker::Request {
            id: 2,
            req: WorkerRequest::Tool {
                chat: ChatId::new(),
                call: ToolCall {
                    id: CallId::new(),
                    provider_id: "p1".into(),
                    name: "gakode__read_file".into(),
                    args: json!({"path": "a.txt"}),
                },
                confine: true,
            },
        },
    )
    .await
    .unwrap();
    let message = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_frame::<FromWorker, _>(&mut client_read),
    )
    .await
    .expect("the worker is still answering after the oversized frame")
    .unwrap()
    .unwrap();
    let FromWorker::Response {
        id: 2,
        response: WorkerResponse::Tool { result },
    } = message
    else {
        panic!("expected a normal Response after the oversized frame, got {message:?}")
    };
    assert_eq!(result.status, ToolStatus::Ok);
}
