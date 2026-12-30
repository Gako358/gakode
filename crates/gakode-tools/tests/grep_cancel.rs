mod common;

use std::sync::Arc;
use std::time::Duration;

use gakode_contracts::{ToolCall, ToolStatus};
use gakode_core::CallId;
use gakode_tools::Tools;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use common::TempRoot;

/// A FIFO with no writer blocks whatever opens it for reading. `rg` given that path as its
/// single search target is then a controllable long-running `rg`, proving cancellation sends a
/// signal to the real subprocess rather than merely abandoning the awaited future.
#[tokio::test]
async fn cancel_ends_a_running_rg() {
    let root = TempRoot::new("grep-cancel");
    let fifo = root.join("blocker");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo must be on PATH");
    assert!(status.success());

    let tools = Arc::new(Tools::new(root.path.clone(), false, 50_000));
    let cancel = CancellationToken::new();
    let fifo_str = fifo.to_string_lossy().into_owned();

    let handle = {
        let tools = tools.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let call = ToolCall {
                id: CallId::new(),
                provider_id: String::new(),
                name: "gakode__grep".to_string(),
                args: json!({"path": fifo_str, "pattern": "x"}),
            };
            // confine = false: rg itself must be the thing blocked on the fifo, not gakode's
            // own confined open of it.
            tools.call(&call, false, cancel).await
        })
    };

    tokio::time::sleep(Duration::from_millis(300)).await;
    cancel.cancel();

    let result = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("grep did not return promptly after cancellation")
        .expect("grep task panicked");

    assert_eq!(result.status, ToolStatus::Cancelled, "{result:?}");
}
