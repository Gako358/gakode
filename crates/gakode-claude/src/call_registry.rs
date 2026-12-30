use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use gakode_contracts::ToolResult;
use gakode_core::CallId;
use serde_json::Value;
use tokio::sync::Notify;

struct PendingCall {
    name: String,
    args: Value,
    call_id: CallId,
}

struct PendingUse {
    name: String,
    args: Value,
    tool_use_id: String,
}

#[derive(Default)]
struct Inner {
    pending_calls: VecDeque<PendingCall>,
    pending_uses: VecDeque<PendingUse>,
    matched: HashMap<String, CallId>,
    results: HashMap<CallId, ToolResult>,
    premature: bool,
}

/// Correlates MCP `call_tool` invocations (name, args) with the `tool_use` blocks
/// the `claude` program later reports for the same call on stdout (IF-05: "match
/// on name and arguments, in order").
pub struct CallRegistry {
    inner: Mutex<Inner>,
    notify: Notify,
}

impl CallRegistry {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            notify: Notify::new(),
        }
    }

    pub fn mark_premature(&self) {
        self.inner.lock().unwrap().premature = true;
        self.notify.notify_waiters();
    }

    pub fn is_premature(&self) -> bool {
        self.inner.lock().unwrap().premature
    }

    /// Called by the MCP handler when a tool call arrives.
    pub fn register_call(&self, name: String, args: Value, call_id: CallId) {
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(pos) = g
                .pending_uses
                .iter()
                .position(|u| u.name == name && u.args == args)
            {
                let u = g.pending_uses.remove(pos).unwrap();
                g.matched.insert(u.tool_use_id, call_id.clone());
            } else {
                g.pending_calls.push_back(PendingCall {
                    name,
                    args,
                    call_id,
                });
            }
        }
        self.notify.notify_waiters();
    }

    /// Called by the MCP handler once the gateway resolved a call.
    pub fn store_result(&self, call_id: CallId, result: ToolResult) {
        self.inner.lock().unwrap().results.insert(call_id, result);
        self.notify.notify_waiters();
    }

    /// Called by the stdout reader for every `tool_use` block of an assistant message.
    pub async fn match_use(&self, name: &str, args: &Value, tool_use_id: &str) -> CallId {
        loop {
            {
                let mut g = self.inner.lock().unwrap();
                if let Some(call_id) = g.matched.get(tool_use_id) {
                    return call_id.clone();
                }
                if let Some(pos) = g
                    .pending_calls
                    .iter()
                    .position(|c| c.name == name && &c.args == args)
                {
                    let c = g.pending_calls.remove(pos).unwrap();
                    g.matched.insert(tool_use_id.to_string(), c.call_id.clone());
                    return c.call_id;
                }
                if !g.pending_uses.iter().any(|u| u.tool_use_id == tool_use_id) {
                    g.pending_uses.push_back(PendingUse {
                        name: name.to_string(),
                        args: args.clone(),
                        tool_use_id: tool_use_id.to_string(),
                    });
                }
            }
            self.notify.notified().await;
        }
    }

    pub async fn wait_premature(&self) {
        loop {
            if self.is_premature() {
                return;
            }
            self.notify.notified().await;
        }
    }

    /// Called by the stdout reader for every `tool_result` block of a reported user message.
    pub async fn take_result(&self, tool_use_id: &str) -> (CallId, ToolResult) {
        loop {
            {
                let mut g = self.inner.lock().unwrap();
                if let Some(call_id) = g.matched.get(tool_use_id).cloned()
                    && let Some(result) = g.results.remove(&call_id)
                {
                    return (call_id, result);
                }
            }
            self.notify.notified().await;
        }
    }
}

impl Default for CallRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gakode_contracts::ToolResult;
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn matches_a_call_registered_before_the_tool_use_is_seen() {
        let registry = CallRegistry::new();
        let call_id = CallId::new();
        registry.register_call(
            "read_file".to_string(),
            json!({"path": "a"}),
            call_id.clone(),
        );

        let matched = registry
            .match_use("read_file", &json!({"path": "a"}), "tool-use-1")
            .await;
        assert_eq!(matched, call_id);
    }

    #[tokio::test]
    async fn matches_a_tool_use_seen_before_the_call_is_registered() {
        let registry = Arc::new(CallRegistry::new());
        let waiting = registry.clone();
        let handle = tokio::spawn(async move {
            waiting
                .match_use("shell_command", &json!({}), "tool-use-2")
                .await
        });
        tokio::task::yield_now().await;
        let call_id = CallId::new();
        registry.register_call("shell_command".to_string(), json!({}), call_id.clone());

        let matched = handle.await.unwrap();
        assert_eq!(matched, call_id);
    }

    #[tokio::test]
    async fn take_result_waits_for_a_result_that_arrives_later() {
        let registry = Arc::new(CallRegistry::new());
        let call_id = CallId::new();
        registry.register_call("read_file".to_string(), json!({}), call_id.clone());
        let matched = registry
            .match_use("read_file", &json!({}), "tool-use-3")
            .await;
        assert_eq!(matched, call_id);

        let waiting = registry.clone();
        let handle = tokio::spawn(async move { waiting.take_result("tool-use-3").await });
        tokio::task::yield_now().await;
        registry.store_result(call_id.clone(), ToolResult::text("done"));

        let (resolved_call, result) = handle.await.unwrap();
        assert_eq!(resolved_call, call_id);
        assert_eq!(result, ToolResult::text("done"));
    }

    #[test]
    fn mark_premature_is_observed() {
        let registry = CallRegistry::new();
        assert!(!registry.is_premature());
        registry.mark_premature();
        assert!(registry.is_premature());
    }

    #[tokio::test]
    async fn two_calls_with_the_same_name_and_arguments_keep_their_order() {
        let registry = CallRegistry::new();
        let first = CallId::new();
        let second = CallId::new();
        registry.register_call("read_file".to_string(), json!({"path": "a"}), first.clone());
        registry.register_call(
            "read_file".to_string(),
            json!({"path": "a"}),
            second.clone(),
        );

        let matched_first = registry
            .match_use("read_file", &json!({"path": "a"}), "tool-use-1")
            .await;
        let matched_second = registry
            .match_use("read_file", &json!({"path": "a"}), "tool-use-2")
            .await;
        assert_eq!(matched_first, first);
        assert_eq!(matched_second, second);
    }

    #[tokio::test]
    async fn two_identical_tool_uses_seen_before_either_call_keep_their_order() {
        let registry = Arc::new(CallRegistry::new());
        let w1 = registry.clone();
        let handle_first = tokio::spawn(async move {
            w1.match_use("shell_command", &json!({}), "tool-use-1")
                .await
        });
        tokio::task::yield_now().await;
        let w2 = registry.clone();
        let handle_second = tokio::spawn(async move {
            w2.match_use("shell_command", &json!({}), "tool-use-2")
                .await
        });
        tokio::task::yield_now().await;

        let first = CallId::new();
        let second = CallId::new();
        registry.register_call("shell_command".to_string(), json!({}), first.clone());
        registry.register_call("shell_command".to_string(), json!({}), second.clone());

        assert_eq!(handle_first.await.unwrap(), first);
        assert_eq!(handle_second.await.unwrap(), second);
    }
}
