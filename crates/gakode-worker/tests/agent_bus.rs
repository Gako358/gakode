//! S-6 proof: `rmcp` must negotiate protocol 2025-11-25 with the real `agent-bus` MCP
//! server. Run via `GAKODE_TEST_MCP=<path to the agent-bus binary>`, built with
//! `nix__build packages.x86_64-linux.agent-bus`:
//!   nix develop -c env GAKODE_TEST_MCP=<program> \
//!     cargo test --locked -p gakode-worker -- --ignored
use std::collections::BTreeMap;

use gakode_contracts::ToolStatus;
use gakode_worker::mcp::{CallEvent, McpPool, McpTarget};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore]
async fn negotiates_2025_11_25_with_agent_bus() {
    let program =
        std::env::var("GAKODE_TEST_MCP").expect("set GAKODE_TEST_MCP to the agent-bus binary path");
    let mut targets = BTreeMap::new();
    targets.insert(
        "bus".to_string(),
        McpTarget::Spawn {
            command: vec![program],
            env: BTreeMap::new(),
        },
    );
    let (pool, status, _late) = McpPool::connect_all(targets, 50_000).await;
    assert!(
        status.iter().all(|s| s.ok),
        "{:?}",
        status
            .iter()
            .map(|s| (&s.name, &s.message))
            .collect::<Vec<_>>()
    );

    let tools = pool.all_tools().await;
    assert!(
        tools.iter().any(|t| t.name == "bus__post"),
        "tools: {tools:?}"
    );
    assert!(
        tools.iter().any(|t| t.name == "bus__read"),
        "tools: {tools:?}"
    );

    let posted = pool
        .call(
            "bus__post",
            json!({"channel": "m1-t12-proof", "sender": "worker", "to": "all", "body": "s-6 proof"}),
            "s-6-proof",
            CancellationToken::new(),
        )
        .await;
    match posted {
        Some(CallEvent::Result(Ok(result))) => assert_eq!(result.status, ToolStatus::Ok),
        other => panic!(
            "expected an Ok post, got a different outcome ({})",
            other.is_some()
        ),
    }
}
