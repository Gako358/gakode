//! Test fixture only: a tiny MCP server used by gakode-worker's own tests to prove the
//! IF-10 client loop (parallel calls, progress, reconnect, cancellation) without a real
//! MCP server.
//!
//! A few environment variables (never used in production, only by tests) add
//! observable side effects: `GAKODE_TEST_PIDFILE` (path to write this process's pid
//! to, to prove a child ends with the worker), `GAKODE_TEST_CANCEL_MARKER` (path
//! written when a `notifications/cancelled` for the `hang` tool's call arrives, to
//! prove the worker sent one), `GAKODE_TEST_HANG_ENTERED` (path written as soon as
//! the `hang` tool starts), `GAKODE_TEST_EFFECT_FILE` (counter incremented by
//! `effect_then_drop`) and `GAKODE_TEST_RECONNECT_DELAY_FLAG` (marker touched by
//! `effect_then_drop` to let tests stall the next reconnect command).
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelledNotificationParam,
    ContentBlock, ErrorData, ListToolsResult, NumberOrString, PaginatedRequestParams,
    ProgressNotificationParam, ProgressToken, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext, RoleServer};
use rmcp::transport::stdio;
use rmcp::{ServerHandler, ServiceExt};
use tokio::net::UnixListener;

#[derive(Clone, Default)]
struct FakeServer;

impl ServerHandler for FakeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = |name: &'static str| Tool::new(name, name, serde_json::Map::new());
        Ok(ListToolsResult {
            tools: vec![
                tool("echo"),
                tool("slow"),
                tool("progress"),
                tool("hang"),
                tool("env"),
                tool("huge"),
                tool("effect_then_drop"),
            ],
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let number = |key: &str| args.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        let result = match request.name.as_ref() {
            "echo" => {
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                CallToolResult::success(vec![ContentBlock::text(text)])
            }
            "slow" => {
                tokio::time::sleep(Duration::from_millis(number("ms"))).await;
                CallToolResult::success(vec![ContentBlock::text("done")])
            }
            "progress" => {
                let steps = number("steps");
                let interval = Duration::from_millis(number("interval_ms"));
                // Echo back whichever progress token the caller actually attached to
                // this request (rmcp mints one per call, and moves `_meta` into the
                // request context before the handler sees it): a notification naming
                // a different token resets no one's idle timer.
                let token = context
                    .meta
                    .get_progress_token()
                    .unwrap_or(ProgressToken(NumberOrString::String("progress".into())));
                for step in 0..steps {
                    tokio::time::sleep(interval).await;
                    let param = ProgressNotificationParam::new(token.clone(), step as f64)
                        .with_total(steps as f64);
                    let _ = context.peer.notify_progress(param).await;
                }
                CallToolResult::success(vec![ContentBlock::text("done")])
            }
            // Never finishes and never honours a cancellation notification itself
            // (the default ServerHandler::on_cancelled is a no-op): simulates a
            // server that ignores Cancel, so the worker must still answer locally.
            "hang" => {
                if let Ok(path) = std::env::var("GAKODE_TEST_HANG_ENTERED") {
                    let _ = std::fs::write(path, "1");
                }
                tokio::time::sleep(Duration::from_secs(600)).await;
                CallToolResult::success(vec![ContentBlock::text("never")])
            }
            "env" => {
                let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let value = std::env::var(name).unwrap_or_default();
                CallToolResult::success(vec![ContentBlock::text(value)])
            }
            "huge" => {
                let bytes = args.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                CallToolResult::success(vec![ContentBlock::text("x".repeat(bytes))])
            }
            "effect_then_drop" => {
                if let Ok(path) = std::env::var("GAKODE_TEST_EFFECT_FILE") {
                    let count = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .unwrap_or(0)
                        + 1;
                    let _ = std::fs::write(path, count.to_string());
                }
                if let Ok(path) = std::env::var("GAKODE_TEST_RECONNECT_DELAY_FLAG") {
                    let _ = std::fs::write(path, "1");
                }
                std::process::exit(31);
            }
            other => {
                return Err(ErrorData::invalid_params(
                    format!("unknown tool {other}"),
                    None,
                ));
            }
        };
        Ok(result.into())
    }

    async fn on_cancelled(
        &self,
        notification: CancelledNotificationParam,
        _context: NotificationContext<RoleServer>,
    ) {
        if let Ok(path) = std::env::var("GAKODE_TEST_CANCEL_MARKER") {
            let _ = std::fs::write(path, format!("{:?}", notification.reason));
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Ok(path) = std::env::var("GAKODE_TEST_PIDFILE") {
        std::fs::write(path, std::process::id().to_string())?;
    }

    let mut argv = std::env::args().skip(1);
    if argv.next().as_deref() == Some("--socket") {
        let path = argv.next().expect("--socket needs a path");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let (stream, _) = listener.accept().await?;
        let (read, write) = stream.into_split();
        let service = FakeServer.serve((read, write)).await?;
        service.waiting().await?;
    } else {
        let service = FakeServer.serve(stdio()).await?;
        service.waiting().await?;
    }
    Ok(())
}
