use gakode_contracts::HookInput;
use serde_json::json;

#[test]
fn hook_input_example_from_plan_deserializes() {
    let raw = json!({
        "hook_name": "lead-workflow-record",
        "hook_type": "postToolCall",
        "session_id": "p-abc123",
        "chat_id": "c-abc123",
        "parent_chat_id": null,
        "agent": "lead",
        "tool": "gakode__spawn_agent",
        "tool_name": "spawn_agent",
        "server": "gakode",
        "tool_call_id": "t-abc123",
        "tool_input": {},
        "tool_response": "...",
        "follow_up_active": false
    });

    let input: HookInput =
        serde_json::from_value(raw).expect("the example deserializes into HookInput");
    assert_eq!(input.session_id, "p-abc123");
    assert_eq!(input.chat_id, "c-abc123");
    assert_eq!(input.parent_chat_id, None);
    assert_eq!(input.agent, "lead");
    assert_eq!(input.tool.as_deref(), Some("gakode__spawn_agent"));
    assert_eq!(input.tool_name.as_deref(), Some("spawn_agent"));
    assert_eq!(input.server.as_deref(), Some("gakode"));
    assert_eq!(input.tool_call_id.as_deref(), Some("t-abc123"));
    assert_eq!(input.tool_response.as_deref(), Some("..."));
    assert!(!input.follow_up_active);
}
