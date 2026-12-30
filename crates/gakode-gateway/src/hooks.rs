use gakode_contracts::HookInput;
use gakode_contracts::{ChatKind, ToolCall, ToolContent, ToolCtx, ToolResult};

pub(crate) fn pre_input(ctx: &ToolCtx, call: &ToolCall) -> HookInput {
    build(ctx, call, None)
}

pub(crate) fn post_input(ctx: &ToolCtx, call: &ToolCall, result: &ToolResult) -> HookInput {
    build(ctx, call, Some(render_result(result)))
}

fn build(ctx: &ToolCtx, call: &ToolCall, tool_response: Option<String>) -> HookInput {
    let (server, tool_name) = split_tool_name(&call.name);
    HookInput {
        session_id: ctx.project.as_str().to_string(),
        chat_id: ctx.chat.as_str().to_string(),
        parent_chat_id: matches!(ctx.kind, ChatKind::Sub)
            .then(|| ctx.root_chat.as_str().to_string()),
        agent: ctx.agent.clone(),
        tool: Some(call.name.clone()),
        tool_name: Some(tool_name),
        server: Some(server),
        tool_call_id: Some(call.id.as_str().to_string()),
        tool_input: Some(call.args.clone()),
        tool_response,
        follow_up_active: ctx.follow_up_active,
    }
}

fn split_tool_name(full: &str) -> (String, String) {
    match full.split_once("__") {
        Some((server, tool)) => (server.to_string(), tool.to_string()),
        None => ("gakode".to_string(), full.to_string()),
    }
}

fn render_result(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .map(|c| match c {
            ToolContent::Text { text } => text.clone(),
            ToolContent::Image { .. } => "[image]".to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_tool_name_splits_on_the_first_double_underscore() {
        assert_eq!(
            split_tool_name("gakode__spawn_agent"),
            ("gakode".into(), "spawn_agent".into())
        );
        assert_eq!(
            split_tool_name("gh__pr_view"),
            ("gh".into(), "pr_view".into())
        );
        assert_eq!(
            split_tool_name("standalone"),
            ("gakode".into(), "standalone".into())
        );
    }
}
