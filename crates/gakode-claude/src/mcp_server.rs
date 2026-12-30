use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gakode_contracts::{
    ToolCall, ToolContent, ToolCtx, ToolGateway, ToolResult, ToolSpec, ToolStatus,
};
use gakode_core::CallId;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use serde_json::Map;
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

use crate::call_registry::CallRegistry;

#[derive(Clone)]
pub struct GakodeMcpHandler {
    tools: Arc<[ToolSpec]>,
    gateway: Arc<dyn ToolGateway>,
    ctx: Arc<ToolCtx>,
    cancel: CancellationToken,
    ready: Arc<AtomicBool>,
    registry: Arc<CallRegistry>,
}

impl GakodeMcpHandler {
    pub fn new(
        tools: Arc<[ToolSpec]>,
        gateway: Arc<dyn ToolGateway>,
        ctx: Arc<ToolCtx>,
        cancel: CancellationToken,
        ready: Arc<AtomicBool>,
        registry: Arc<CallRegistry>,
    ) -> Self {
        Self {
            tools,
            gateway,
            ctx,
            cancel,
            ready,
            registry,
        }
    }
}

impl ServerHandler for GakodeMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = self.tools.iter().map(spec_to_tool).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if !self.ready.load(Ordering::SeqCst) {
            self.registry.mark_premature();
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "gakode: tool calls are refused before init is accepted",
            )])
            .into());
        }
        let name = request.name.to_string();
        let args = request
            .arguments
            .map(serde_json::Value::Object)
            .unwrap_or_else(|| serde_json::Value::Object(Map::new()));
        let call_id = CallId::new();
        self.registry
            .register_call(name.clone(), args.clone(), call_id.clone());
        let call = ToolCall {
            id: call_id.clone(),
            provider_id: String::new(),
            name,
            args,
        };
        let result = self
            .gateway
            .call(&self.ctx, call, self.cancel.clone())
            .await;
        self.registry.store_result(call_id, result.clone());
        Ok(result_to_mcp(&result).into())
    }
}

fn spec_to_tool(spec: &ToolSpec) -> Tool {
    let schema = spec.input_schema.as_object().cloned().unwrap_or_default();
    Tool::new(
        spec.name.clone(),
        spec.description.clone(),
        Arc::new(schema),
    )
}

fn result_to_mcp(result: &ToolResult) -> CallToolResult {
    let content = result.content.iter().map(content_to_mcp).collect();
    if result.status == ToolStatus::Ok {
        CallToolResult::success(content)
    } else {
        CallToolResult::error(content)
    }
}

fn content_to_mcp(c: &ToolContent) -> ContentBlock {
    match c {
        ToolContent::Text { text } => ContentBlock::text(text.clone()),
        ToolContent::Image { media_type, data } => {
            ContentBlock::image(data.clone(), media_type.clone())
        }
    }
}

/// Accepts connections on `socket_path` (created 0600) and serves `handler` on
/// each one until `cancel` fires. The engine runs exactly one such server per turn.
pub async fn serve(
    socket_path: PathBuf,
    handler: GakodeMcpHandler,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    if socket_path.exists() {
        std::fs::remove_file(&socket_path)?;
    }
    let listener = UnixListener::bind(&socket_path)?;
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let (rd, wr) = tokio::io::split(stream);
                match handler.clone().serve((rd, wr)).await {
                    // Dropping `running` on cancellation is enough: its own drop guard
                    // cancels the connection, there is no separate handle to await.
                    Ok(running) => {
                        tokio::select! {
                            _ = running.waiting() => {}
                            _ = cancel.cancelled() => return Ok(()),
                        }
                    }
                    Err(_) => continue,
                }
            }
        }
    }
}
