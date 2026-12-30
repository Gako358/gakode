use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CancelledNotificationParam, ClientJsonRpcMessage,
    ClientRequest, ServerJsonRpcMessage, ServerResult,
};
use rmcp::service::{PeerRequestOptions, RunningService, ServiceError};
use rmcp::transport::{TokioChildProcess, Transport};
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use gakode_contracts::{McpStatus, ToolContent, ToolResult, ToolSpec, ToolStatus, WorkerError};

const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const HARD_LIMIT: Duration = Duration::from_secs(35 * 60);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);
const PARTIAL_OUTPUT_DIR: &str = "/tmp/gakode";

#[derive(Clone)]
pub enum McpTarget {
    Spawn {
        command: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Socket {
        path: PathBuf,
    },
}

enum CallError {
    Cancelled,
    Timeout,
    Disconnected(String),
}

#[derive(Clone, Copy)]
struct CallLimits {
    idle: Duration,
    hard: Duration,
    max_bytes: usize,
}

// Until discovery succeeds, return the process to the reconnect attempt on drop.
// rmcp drops the transport directly during initialization, but a running service
// calls close first, which normally gives a stalled process two 3s grace periods.
struct ReconnectTransport {
    inner: Option<(TokioChildProcess, oneshot::Sender<TokioChildProcess>)>,
}

impl Transport<RoleClient> for ReconnectTransport {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: ClientJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.inner.as_mut().expect("live transport").0.send(item)
    }

    async fn receive(&mut self) -> Option<ServerJsonRpcMessage> {
        let (process, _) = self.inner.as_mut().expect("live transport");
        process.receive().await
    }

    async fn close(&mut self) -> std::io::Result<()> {
        let (process, reclaim) = self.inner.as_mut().expect("live transport");
        if reclaim.is_closed() {
            process.graceful_shutdown().await?;
        }
        Ok(())
    }
}

impl Drop for ReconnectTransport {
    fn drop(&mut self) {
        if let Some((process, reclaim)) = self.inner.take() {
            let _ = reclaim.send(process);
        }
    }
}

pub struct McpClient {
    name: String,
    service: RunningService<RoleClient, ()>,
}

impl McpClient {
    pub async fn connect(name: String, target: &McpTarget) -> Result<Self, String> {
        Self::connect_inner(name, target, None).await
    }

    async fn connect_inner(
        name: String,
        target: &McpTarget,
        reclaim: Option<oneshot::Sender<TokioChildProcess>>,
    ) -> Result<Self, String> {
        let service = match target {
            McpTarget::Spawn { command, env } => {
                let (program, rest) = command
                    .split_first()
                    .ok_or_else(|| "empty mcp command".to_string())?;
                let mut cmd = Command::new(program);
                cmd.args(rest);
                for (key, value) in env {
                    cmd.env(key, value);
                }
                // Above gakode_core::MAX_FRAME: our own output_bytes truncation (in
                // `map_result`) must get the chance to run before rmcp's own child-process
                // line-length cap would otherwise tear the connection down first.
                let (transport, _stderr) = TokioChildProcess::builder(cmd)
                    .max_line_length(2 * gakode_core::MAX_FRAME)
                    .spawn()
                    .map_err(|e| e.to_string())?;
                if let Some(reclaim) = reclaim {
                    ().serve(ReconnectTransport {
                        inner: Some((transport, reclaim)),
                    })
                    .await
                } else {
                    ().serve(transport).await
                }
                .map_err(|e| e.to_string())?
            }
            McpTarget::Socket { path } => {
                let stream = UnixStream::connect(path).await.map_err(|e| e.to_string())?;
                let (read, write) = stream.into_split();
                ().serve((read, write)).await.map_err(|e| e.to_string())?
            }
        };
        Ok(Self { name, service })
    }

    pub async fn list_tools(&self) -> Result<Vec<ToolSpec>, String> {
        let result = self
            .service
            .list_tools(Default::default())
            .await
            .map_err(|e| e.to_string())?;
        Ok(result
            .tools
            .into_iter()
            .map(|tool| self.spec(tool))
            .collect())
    }

    fn spec(&self, tool: rmcp::model::Tool) -> ToolSpec {
        ToolSpec {
            name: format!("{}__{}", self.name, tool.name),
            description: tool.description.map(|d| d.to_string()).unwrap_or_default(),
            input_schema: Value::Object((*tool.input_schema).clone()),
        }
    }

    /// Per-call idle reset and hard limit, and a `notifications/cancelled` sent when
    /// `cancel` fires, both via rmcp's own request machinery (`PeerRequestOptions`),
    /// not a hand-rolled timer: rmcp mints a fresh progress token per request and
    /// resets `idle` itself whenever a progress notification names that token, so
    /// this is exact per-call tracking, not an approximation shared across calls.
    async fn call(
        &self,
        tool: &str,
        args: Value,
        call_id: &str,
        cancel: CancellationToken,
        limits: CallLimits,
    ) -> Result<ToolResult, CallError> {
        let mut params = CallToolRequestParams::new(tool.to_string());
        if let Some(object) = args.as_object().cloned() {
            params = params.with_arguments(object);
        }
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
        let options = PeerRequestOptions::with_timeout(limits.idle)
            .reset_timeout_on_progress()
            .with_max_total_timeout(limits.hard);
        let handle = self
            .service
            .peer()
            .send_request_with_option(request, options)
            .await
            .map_err(|e| CallError::Disconnected(e.to_string()))?;
        let request_id = handle.id.clone();
        let peer = self.service.peer().clone();
        let mut response_task = tokio::spawn(async move { handle.await_response().await });
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = peer
                    .notify_cancelled(CancelledNotificationParam::new(
                        Some(request_id),
                        Some("cancelled by gakode-worker".to_string()),
                    ))
                    .await;
                response_task.abort();
                Err(CallError::Cancelled)
            }
            joined = &mut response_task => {
                let response = joined.map_err(|e| CallError::Disconnected(e.to_string()))?;
                match response {
                    Ok(ServerResult::CallToolResult(result)) => Ok(map_result(result, limits.max_bytes, call_id)),
                    Ok(_) => Err(CallError::Disconnected("unexpected mcp response type".to_string())),
                    Err(ServiceError::Timeout { .. }) => Err(CallError::Timeout),
                    Err(e) => Err(CallError::Disconnected(e.to_string())),
                }
            }
        }
    }
}

/// Cuts `data` in the middle above `max_bytes`, saving the full text to
/// `/tmp/gakode/<call_id>.txt` and naming it in the cut marker (IF-10).
fn truncate_bytes(data: &[u8], max_bytes: usize, call_id: &str, label: &str) -> String {
    if data.len() <= max_bytes {
        return String::from_utf8_lossy(data).into_owned();
    }
    let half = max_bytes / 2;
    let path = PathBuf::from(PARTIAL_OUTPUT_DIR).join(format!("{call_id}.txt"));
    let saved = std::fs::create_dir_all(PARTIAL_OUTPUT_DIR)
        .and_then(|_| std::fs::write(&path, data))
        .is_ok();
    let head = String::from_utf8_lossy(&data[..half]).into_owned();
    let tail = String::from_utf8_lossy(&data[data.len() - half..]).into_owned();
    let omitted = data.len() - 2 * half;
    let marker = if saved {
        format!(
            "\n...{omitted} bytes of {label} omitted, full output at {}...\n",
            path.display()
        )
    } else {
        format!("\n...{omitted} bytes of {label} omitted...\n")
    };
    format!("{head}{marker}{tail}")
}

fn map_result(result: rmcp::model::CallToolResult, max_bytes: usize, call_id: &str) -> ToolResult {
    let content = result
        .content
        .into_iter()
        .filter_map(|c| match c {
            rmcp::model::ContentBlock::Text(t) => {
                let text = truncate_bytes(t.text.as_bytes(), max_bytes, call_id, "mcp result");
                Some(ToolContent::Text { text })
            }
            rmcp::model::ContentBlock::Image(i) => {
                if i.data.len() > max_bytes {
                    Some(ToolContent::Text {
                        text: format!(
                            "(image omitted: {} bytes over the {max_bytes} byte limit)",
                            i.data.len()
                        ),
                    })
                } else {
                    Some(ToolContent::Image {
                        media_type: i.mime_type,
                        data: i.data,
                    })
                }
            }
            _ => None,
        })
        .collect();
    ToolResult {
        status: if result.is_error.unwrap_or(false) {
            ToolStatus::Error
        } else {
            ToolStatus::Ok
        },
        content,
        display: None,
    }
}

async fn cleanup_reconnect_process(
    server_name: String,
    process: oneshot::Receiver<TokioChildProcess>,
) {
    let Ok(process) = process.await else {
        return;
    };
    let Some(mut child) = process.into_inner() else {
        return;
    };
    if let Err(e) = child.start_kill()
        && e.kind() != std::io::ErrorKind::InvalidInput
    {
        tracing::warn!(%server_name, %e, "failed to kill reconnect process group");
        return;
    }
    if let Err(e) = child.wait().await {
        tracing::warn!(%server_name, %e, "failed to reap reconnect process group");
    }
}

struct McpServer {
    target: McpTarget,
    client: Option<Arc<McpClient>>,
    tools: Vec<ToolSpec>,
    /// Whether the single allowed reconnect for the *current* connection has already
    /// run. Reset to `false` on a successful reconnect, so a later, separate drop of
    /// that (now healthy) connection gets its own one-time reconnect too.
    reconnected: bool,
}

pub enum CallEvent {
    Result(Result<ToolResult, WorkerError>),
    /// A drop was detected and the one allowed reconnect ran. `result` answers the call
    /// that triggered it; `tools` is the recomputed full catalog for `ToolsChanged`.
    Reconnected {
        result: Result<ToolResult, WorkerError>,
        tools: Vec<ToolSpec>,
        notice: String,
    },
}

type Servers = Arc<Mutex<BTreeMap<String, McpServer>>>;

/// One connection per MCP server for the worker's lifetime; after a drop, exactly one
/// reconnect, then a `ToolsChanged` and a `Notice` (IF-10).
pub struct McpPool {
    servers: Servers,
    limits: CallLimits,
}

impl McpPool {
    pub async fn connect_all(
        targets: BTreeMap<String, McpTarget>,
        output_bytes: usize,
    ) -> (Self, Vec<McpStatus>, mpsc::UnboundedReceiver<()>) {
        Self::connect_all_with_timeouts(
            targets,
            IDLE_TIMEOUT,
            HARD_LIMIT,
            STARTUP_TIMEOUT,
            output_bytes,
        )
        .await
    }

    /// `Ready` is sent once every server has answered or `startup_timeout` elapses,
    /// whichever comes first (IF-10); the rest (if any) keep connecting in the
    /// background and are added later with a `ToolsChanged` signalled on `late_rx`.
    pub async fn connect_all_with_timeouts(
        targets: BTreeMap<String, McpTarget>,
        idle_timeout: Duration,
        hard_limit: Duration,
        startup_timeout: Duration,
        output_bytes: usize,
    ) -> (Self, Vec<McpStatus>, mpsc::UnboundedReceiver<()>) {
        let mut set = JoinSet::new();
        for (name, target) in targets {
            set.spawn(async move {
                let client = McpClient::connect(name.clone(), &target).await;
                (name, target, client)
            });
        }
        let servers: Servers = Arc::new(Mutex::new(BTreeMap::new()));
        let mut status = Vec::new();
        let deadline = tokio::time::Instant::now() + startup_timeout;
        while let Ok(Some(joined)) = tokio::time::timeout_at(deadline, set.join_next()).await {
            let Ok((name, target, client)) = joined else {
                continue;
            };
            let entry_status = insert_connected(&servers, name, target, client).await;
            status.push(entry_status);
        }
        let (late_tx, late_rx) = mpsc::unbounded_channel();
        if !set.is_empty() {
            let late_servers = servers.clone();
            tokio::spawn(async move {
                while let Some(joined) = set.join_next().await {
                    let Ok((name, target, client)) = joined else {
                        continue;
                    };
                    insert_connected(&late_servers, name, target, client).await;
                    let _ = late_tx.send(());
                }
            });
        }
        let limits = CallLimits {
            idle: idle_timeout,
            hard: hard_limit,
            max_bytes: output_bytes,
        };
        (Self { servers, limits }, status, late_rx)
    }

    pub async fn all_tools(&self) -> Vec<ToolSpec> {
        self.servers
            .lock()
            .await
            .values()
            .flat_map(|s| s.tools.clone())
            .collect()
    }

    /// `None` when no server owns this name.
    pub async fn call(
        &self,
        full_name: &str,
        args: Value,
        call_id: &str,
        cancel: CancellationToken,
    ) -> Option<CallEvent> {
        let (server_name, short) = full_name.split_once("__")?;
        let (server_name, short) = (server_name.to_string(), short.to_string());
        let client = {
            let servers = self.servers.lock().await;
            let server = servers.get(&server_name)?;
            server.client.clone()
        };
        let Some(client) = client else {
            return Some(CallEvent::Result(Err(WorkerError::Crashed {
                message: format!("mcp {server_name} is unavailable"),
            })));
        };
        match client
            .call(&short, args, call_id, cancel.clone(), self.limits)
            .await
        {
            Ok(result) => Some(CallEvent::Result(Ok(result))),
            Err(CallError::Cancelled) => Some(CallEvent::Result(Err(WorkerError::Cancelled))),
            Err(CallError::Timeout) => Some(CallEvent::Result(Err(WorkerError::Timeout))),
            Err(CallError::Disconnected(cause)) => {
                Some(self.reconnect(&server_name, &client, cancel, cause).await)
            }
        }
    }

    async fn reconnect(
        &self,
        server_name: &str,
        dropped: &Arc<McpClient>,
        cancel: CancellationToken,
        cause: String,
    ) -> CallEvent {
        let target = {
            let mut servers = self.servers.lock().await;
            let Some(server) = servers.get_mut(server_name) else {
                return CallEvent::Result(Err(WorkerError::Crashed { message: cause }));
            };
            // A parallel call may report the old drop after its replacement is live.
            if server.reconnected
                || !server
                    .client
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, dropped))
            {
                return CallEvent::Result(Err(WorkerError::Crashed { message: cause }));
            }
            server.reconnected = true;
            server.client = None;
            server.tools.clear();
            server.target.clone()
        };
        let (reclaim, process) = oneshot::channel();
        let reconnect_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(WorkerError::Cancelled),
            reconnect = tokio::time::timeout(RECONNECT_TIMEOUT, async {
                let client = McpClient::connect_inner(server_name.to_string(), &target, Some(reclaim)).await?;
                let tools = client.list_tools().await?;
                Ok::<_, String>((Arc::new(client), tools))
            }) => match reconnect {
                Ok(result) => result.map_err(|message| WorkerError::Crashed {
                    message: format!("mcp {server_name} failed to reconnect: {message}"),
                }),
                Err(_) => Err(WorkerError::Crashed {
                    message: format!("mcp {server_name} reconnect timed out after a drop: {cause}"),
                }),
            },
        };
        let (error, outcome) = match reconnect_result {
            Ok((client, tools)) => {
                drop(process);
                let mut servers = self.servers.lock().await;
                if let Some(server) = servers.get_mut(server_name) {
                    server.client = Some(client);
                    server.tools = tools;
                    server.reconnected = false;
                }
                (
                    WorkerError::Crashed {
                        message: format!(
                            "mcp {server_name} dropped response: {cause}; operation not replayed"
                        ),
                    },
                    "reconnected",
                )
            }
            Err(error) => {
                let cleanup =
                    tokio::spawn(cleanup_reconnect_process(server_name.to_string(), process));
                match tokio::time::timeout(RECONNECT_CLEANUP_TIMEOUT, cleanup).await {
                    Ok(Ok(())) => {}
                    Ok(Err(join_error)) => {
                        tracing::warn!(%server_name, %join_error, "reconnect cleanup task failed");
                    }
                    Err(_) => {
                        tracing::warn!(
                            %server_name,
                            "reconnect cleanup timed out; continuing in background"
                        );
                    }
                }
                let outcome = if matches!(error, WorkerError::Cancelled) {
                    "reconnect cancelled"
                } else {
                    "reconnect failed"
                };
                (error, outcome)
            }
        };
        CallEvent::Reconnected {
            result: Err(error),
            tools: self.all_tools().await,
            notice: format!(
                "mcp {server_name} {outcome} after a drop; messages sent while it was down are lost"
            ),
        }
    }
}

async fn insert_connected(
    servers: &Servers,
    name: String,
    target: McpTarget,
    client: Result<McpClient, String>,
) -> McpStatus {
    match client {
        Ok(client) => {
            let tools = client.list_tools().await.unwrap_or_default();
            let status = McpStatus {
                name: name.clone(),
                ok: true,
                message: None,
            };
            servers.lock().await.insert(
                name,
                McpServer {
                    target,
                    client: Some(Arc::new(client)),
                    tools,
                    reconnected: false,
                },
            );
            status
        }
        Err(message) => {
            let status = McpStatus {
                name: name.clone(),
                ok: false,
                message: Some(message),
            };
            servers.lock().await.insert(
                name,
                McpServer {
                    target,
                    client: None,
                    tools: Vec::new(),
                    reconnected: false,
                },
            );
            status
        }
    }
}
