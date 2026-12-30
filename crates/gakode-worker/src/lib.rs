pub mod config;
pub mod context;
pub mod dispatch;
pub mod mcp;

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use gakode_contracts::{
    FromWorker, PROTOCOL, ToWorker, WorkerError, WorkerInit, WorkerReady, WorkerRequest,
};
use gakode_core::{FrameError, read_frame, write_frame};
use gakode_exec::{Exec, Hooks};
use gakode_tools::Tools;

use config::{Args, WorkerConfig, default_shell, jail_mcp_socket};
use dispatch::Worker;
use mcp::{McpPool, McpTarget};

/// Not a real tool: a sentinel name that makes the request handler panic, so tests can
/// prove a panic in one request answers that request (`Crashed`) without ending the
/// worker or its other in-flight requests. No legitimate tool name collides with it.
pub const TEST_PANIC_TOOL: &str = "__gakode_worker_test_panic__";

fn io_err(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}

fn build_targets(init: &WorkerInit, config: Option<&WorkerConfig>) -> BTreeMap<String, McpTarget> {
    let mut targets = BTreeMap::new();
    match config {
        Some(config) => {
            for name in config.mcp_servers.keys() {
                targets.insert(
                    name.clone(),
                    McpTarget::Socket {
                        path: jail_mcp_socket(name),
                    },
                );
            }
        }
        None => {
            for (name, def) in &init.mcp {
                targets.insert(
                    name.clone(),
                    McpTarget::Spawn {
                        command: def.command.clone(),
                        env: def.env.clone(),
                    },
                );
            }
        }
    }
    targets
}

/// The IF-10 request loop. Generic over the transport so tests can run it over an
/// in-memory pipe instead of real stdio.
pub async fn serve<R, W>(mut reader: R, writer: W, args: Args) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let init = match read_frame::<ToWorker, _>(&mut reader)
        .await
        .map_err(io_err)?
    {
        Some(ToWorker::Init { init }) => init,
        Some(_) => return Err(io_err("expected Init as the first message")),
        None => return Ok(()),
    };

    let (out_tx, out_rx) = mpsc::unbounded_channel::<FromWorker>();
    let writer_task = tokio::spawn(run_writer(writer, out_rx));

    if init.protocol != PROTOCOL {
        let _ = out_tx.send(FromWorker::Error {
            id: 0,
            error: WorkerError::Invalid {
                message: format!(
                    "protocol mismatch: worker supports {PROTOCOL}, daemon sent {}",
                    init.protocol
                ),
            },
        });
        drop(out_tx);
        let _ = writer_task.await;
        return Ok(());
    }

    let worker_config = match &args.config_file {
        Some(path) => Some(WorkerConfig::load(path)?),
        None => None,
    };
    let shell = worker_config
        .as_ref()
        .map(|c| c.shell.clone())
        .unwrap_or_else(default_shell);

    let tools = Tools::new(init.root.clone(), init.jailed, init.output_bytes);
    let exec = Exec::new(init.root.clone(), shell, init.output_bytes);
    let hooks = Hooks::new(init.hooks.clone(), init.jailed).map_err(io_err)?;

    let targets = build_targets(&init, worker_config.as_ref());
    let (mcp, mcp_status, mut late_rx) = McpPool::connect_all(targets, init.output_bytes).await;

    let worker = Arc::new(Worker::new(tools, exec, hooks, mcp, init.root.clone()));
    let agents_md = context::read_context(&init.root);
    let catalog = worker.catalog().await;
    let _ = out_tx.send(FromWorker::Ready {
        ready: WorkerReady {
            protocol: init.protocol,
            tools: catalog,
            mcp: mcp_status,
            agents_md,
        },
    });

    // A server that only finishes connecting after the startup window still gets
    // folded in, announced with a `ToolsChanged` carrying the recomputed catalog.
    tokio::spawn({
        let worker = worker.clone();
        let out_tx = out_tx.clone();
        async move {
            while late_rx.recv().await.is_some() {
                let catalog = worker.catalog().await;
                let _ = out_tx.send(FromWorker::ToolsChanged { tools: catalog });
            }
        }
    });

    loop {
        match read_frame::<ToWorker, _>(&mut reader).await {
            Ok(Some(ToWorker::Init { .. })) => continue,
            Ok(Some(ToWorker::Request { id, req })) => {
                let worker = worker.clone();
                let out_tx = out_tx.clone();
                let cancel = worker.register_call(id).await;
                tokio::spawn(async move {
                    let outcome =
                        run_request_isolated(worker.clone(), id, req, cancel, out_tx.clone()).await;
                    worker.end_call(id).await;
                    let message = match outcome {
                        Ok(response) => FromWorker::Response { id, response },
                        Err(error) => FromWorker::Error { id, error },
                    };
                    let _ = out_tx.send(message);
                });
            }
            Ok(Some(ToWorker::Cancel { id })) => worker.cancel_call(id).await,
            Ok(Some(ToWorker::Shutdown)) | Ok(None) => break,
            Err(e) => {
                tracing::error!("worker stdin: {e}");
                break;
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

/// Runs one request's handler in its own task, so a panic there answers only that
/// request (`Crashed`) instead of silently dropping the response or taking down the
/// task that drives the rest of the worker's request loop and writer.
async fn run_request_isolated(
    worker: Arc<Worker>,
    id: u64,
    req: WorkerRequest,
    cancel: tokio_util::sync::CancellationToken,
    out_tx: mpsc::UnboundedSender<FromWorker>,
) -> Result<gakode_contracts::WorkerResponse, WorkerError> {
    let handle = tokio::spawn(async move {
        if let WorkerRequest::Tool { ref call, .. } = req
            && call.name == TEST_PANIC_TOOL
        {
            panic!("gakode-worker test: deliberate panic for resilience testing");
        }
        worker.handle(id, req, cancel, out_tx).await
    });
    match handle.await {
        Ok(result) => result,
        Err(join_err) => Err(WorkerError::Crashed {
            message: format!("request {id} panicked: {join_err}"),
        }),
    }
}

async fn run_writer<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut rx: mpsc::UnboundedReceiver<FromWorker>,
) {
    while let Some(message) = rx.recv().await {
        match write_frame(&mut writer, &message).await {
            Ok(()) => {}
            Err(FrameError::TooLarge(len)) => {
                tracing::warn!("dropped an oversized frame ({len} bytes), substituting an error");
                if let Some(fallback) = oversized_fallback(&message, len)
                    && write_frame(&mut writer, &fallback).await.is_err()
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// A small `Error` frame to send instead of one that was too large to fit in
/// `MAX_FRAME`, so a client waiting on this id still gets an answer and the writer
/// keeps serving the rest of the connection.
fn oversized_fallback(message: &FromWorker, len: usize) -> Option<FromWorker> {
    let id = match message {
        FromWorker::Response { id, .. }
        | FromWorker::Error { id, .. }
        | FromWorker::Progress { id, .. } => *id,
        _ => return None,
    };
    Some(FromWorker::Error {
        id,
        error: WorkerError::Crashed {
            message: format!("result too large to send ({len} bytes)"),
        },
    })
}
