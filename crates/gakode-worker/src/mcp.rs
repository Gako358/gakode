use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CancelledNotificationParam, ClientRequest, ServerResult,
};
use rmcp::service::{PeerRequestOptions, RunningService, ServiceError};
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use gakode_contracts::{McpStatus, ToolContent, ToolResult, ToolSpec, ToolStatus, WorkerError};

const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const HARD_LIMIT: Duration = Duration::from_secs(35 * 60);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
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

pub struct McpClient {
    name: String,
    service: RunningService<RoleClient, ()>,
}

impl McpClient {
    pub async fn connect(name: String, target: &McpTarget) -> Result<Self, String> {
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
                ().serve(transport).await.map_err(|e| e.to_string())?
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
            .call(&short, args.clone(), call_id, cancel.clone(), self.limits)
            .await
        {
            Ok(result) => Some(CallEvent::Result(Ok(result))),
            Err(CallError::Cancelled) => Some(CallEvent::Result(Err(WorkerError::Cancelled))),
            Err(CallError::Timeout) => Some(CallEvent::Result(Err(WorkerError::Timeout))),
            Err(CallError::Disconnected(cause)) => Some(
                self.reconnect(&server_name, &short, args, call_id, cancel, cause)
                    .await,
            ),
        }
    }

    async fn reconnect(
        &self,
        server_name: &str,
        short: &str,
        args: Value,
        call_id: &str,
        cancel: CancellationToken,
        cause: String,
    ) -> CallEvent {
        let target = {
            let mut servers = self.servers.lock().await;
            let Some(server) = servers.get_mut(server_name) else {
                return CallEvent::Result(Err(WorkerError::Crashed { message: cause }));
            };
            if server.reconnected {
                server.client = None;
                server.tools = Vec::new();
                return CallEvent::Result(Err(WorkerError::Crashed { message: cause }));
            }
            server.reconnected = true;
            server.target.clone()
        };
        let notice_prefix = format!("mcp {server_name} reconnected after a drop");
        let (client, tools, reconnect_ok) =
            match McpClient::connect(server_name.to_string(), &target).await {
                Ok(client) => {
                    let tools = client.list_tools().await.unwrap_or_default();
                    (Some(Arc::new(client)), tools, true)
                }
                Err(_) => (None, Vec::new(), false),
            };
        let result = match &client {
            Some(client) => match client.call(short, args, call_id, cancel, self.limits).await {
                Ok(result) => Ok(result),
                Err(CallError::Cancelled) => Err(WorkerError::Cancelled),
                Err(CallError::Timeout) => Err(WorkerError::Timeout),
                Err(CallError::Disconnected(message)) => Err(WorkerError::Crashed { message }),
            },
            None => Err(WorkerError::Crashed {
                message: format!("mcp {server_name} failed to reconnect: {cause}"),
            }),
        };
        let all_tools = {
            let mut servers = self.servers.lock().await;
            if let Some(server) = servers.get_mut(server_name) {
                server.client = client;
                server.tools = tools;
                server.reconnected = !reconnect_ok;
            }
            servers.values().flat_map(|s| s.tools.clone()).collect()
        };
        CallEvent::Reconnected {
            result,
            tools: all_tools,
            notice: format!("{notice_prefix}; messages sent while it was down are lost"),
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
