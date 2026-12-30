use gakode_core::config::ApprovalMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookInput {
    pub session_id: String,
    pub chat_id: String,
    pub parent_chat_id: Option<String>,
    pub agent: String,
    pub tool: Option<String>,
    pub tool_name: Option<String>,
    pub server: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_input: Option<Value>,
    pub tool_response: Option<String>,
    pub follow_up_active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HookOutcome {
    pub approval: Option<ApprovalMode>,
    pub reject: Option<String>,
    pub follow_up: Option<String>,
    pub system_messages: Vec<String>,
    pub additional_context: Vec<String>,
    pub notices: Vec<String>,
}
