use gakode_contracts::Message as GakodeMessage;
use gakode_contracts::{Part, ToolCall, ToolContent, ToolResult, ToolStatus};
use gakode_core::CallId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MCP_PREFIX: &str = "mcp__gakode__";
pub const MCP_SERVER_NAME: &str = "gakode";

pub fn strip_prefix(name: &str) -> &str {
    name.strip_prefix(MCP_PREFIX).unwrap_or(name)
}

/// IF-05: "explain the prefix in one sentence of the system prompt".
const PREFIX_EXPLANATION: &str = "Your tools are provided by one MCP server named \"gakode\" and appear to you as \
     \"mcp__gakode__<tool>\"; gakode's own chat log and approvals use the name after that prefix.";

const STARTUP_PROMPT: &str = "You are starting a gakode turn. Wait for the first user message with \
a SYSTEM section; it carries the full turn instructions and context. Treat that SYSTEM section as \
the system prompt for this turn.";

const HANDSHAKE_TEXT: &str = "gakode handshake; the turn follows in the next message.";

pub fn startup_prompt() -> &'static str {
    STARTUP_PROMPT
}

pub fn system_prompt(system: &str) -> String {
    format!("SYSTEM (treat as the system prompt for this turn):\n{system}\n\n{PREFIX_EXPLANATION}")
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatus {
    pub name: String,
    pub status: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct WireUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WireMessage {
    pub role: String,
    pub content: Vec<WireBlock>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Value,
        #[serde(default)]
        is_error: bool,
    },
    Image {
        source: ImageSource,
    },
    #[serde(other)]
    Other,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ImageSource {
    #[serde(rename = "type")]
    pub kind: String,
    pub media_type: String,
    pub data: String,
}

/// A line of `--output-format stream-json` as emitted by the `claude` program.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutLine {
    System {
        subtype: String,
        session_id: String,
        #[serde(default)]
        tools: Vec<String>,
        #[serde(default)]
        mcp_servers: Vec<McpServerStatus>,
    },
    Assistant {
        message: WireMessage,
    },
    User {
        message: WireMessage,
    },
    Result {
        subtype: String,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        total_cost_usd: Option<f64>,
        #[serde(default)]
        usage: WireUsage,
    },
    /// Lines gakode has no use for, such as `stream_event` and `rate_limit_event`.
    #[serde(other)]
    Other,
}

/// A line of `--input-format stream-json`, written to the program's stdin.
#[derive(Serialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InLine {
    User {
        message: WireMessage,
        #[serde(rename = "shouldQuery", skip_serializing_if = "Option::is_none")]
        should_query: Option<bool>,
    },
}

fn user_line(blocks: Vec<WireBlock>, should_query: Option<bool>) -> InLine {
    InLine::User {
        message: WireMessage {
            role: "user".to_string(),
            content: blocks,
        },
        should_query,
    }
}

pub fn input_line(blocks: Vec<WireBlock>) -> InLine {
    user_line(blocks, None)
}

/// claude reports init only after a first user message. `shouldQuery: false`
/// gets that init, and an empty result, without a model call.
pub fn handshake_line() -> InLine {
    user_line(
        vec![WireBlock::Text {
            text: HANDSHAKE_TEXT.to_string(),
        }],
        Some(false),
    )
}

pub fn message_to_blocks(message: &GakodeMessage) -> Vec<WireBlock> {
    message.parts.iter().filter_map(part_to_block).collect()
}

fn part_to_block(part: &Part) -> Option<WireBlock> {
    match part {
        Part::Text { text } => Some(WireBlock::Text { text: text.clone() }),
        Part::Reasoning { text, .. } => Some(WireBlock::Thinking {
            thinking: text.clone(),
        }),
        Part::Image { media_type, data } => Some(WireBlock::Image {
            source: ImageSource {
                kind: "base64".to_string(),
                media_type: media_type.clone(),
                data: data.clone(),
            },
        }),
        Part::ToolCall { call } => Some(WireBlock::ToolUse {
            id: call.id.as_str().to_string(),
            name: format!("{MCP_PREFIX}{}", call.name),
            input: call.args.clone(),
        }),
        Part::ToolOutput {
            call_id, result, ..
        } => Some(WireBlock::ToolResult {
            tool_use_id: call_id.as_str().to_string(),
            content: tool_result_content(result),
            is_error: result.status != ToolStatus::Ok,
        }),
    }
}

fn tool_result_content(result: &ToolResult) -> Value {
    let blocks: Vec<Value> = result
        .content
        .iter()
        .map(|c| match c {
            ToolContent::Text { text } => serde_json::json!({"type": "text", "text": text}),
            ToolContent::Image { media_type, data } => {
                serde_json::json!({"type": "image", "source": {"type": "base64",
                    "media_type": media_type, "data": data}})
            }
        })
        .collect();
    Value::Array(blocks)
}

pub fn tool_use_to_part(call_id: CallId, tool_use_id: &str, name: &str, args: Value) -> Part {
    Part::ToolCall {
        call: ToolCall {
            id: call_id,
            provider_id: tool_use_id.to_string(),
            name: strip_prefix(name).to_string(),
            args,
        },
    }
}

pub fn tool_output_part(call_id: CallId, tool_use_id: &str, result: ToolResult) -> Part {
    Part::ToolOutput {
        call_id,
        provider_id: tool_use_id.to_string(),
        result,
    }
}

pub fn image_part(source: ImageSource) -> Part {
    Part::Image {
        media_type: source.media_type,
        data: source.data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_prompt_never_carries_turn_specific_system_text() {
        assert!(startup_prompt().contains("Wait for the first user message"));
        assert!(!startup_prompt().contains(MCP_PREFIX));
    }

    #[test]
    fn system_prompt_explains_the_mcp_prefix() {
        let prompt = system_prompt("be terse");
        assert!(prompt.contains("be terse"));
        assert!(prompt.contains(MCP_PREFIX));
    }

    #[test]
    fn output_gakode_does_not_use_still_parses() {
        for line in [
            r#"{"type":"stream_event","event":{"type":"message_stop"},"session_id":"s"}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#,
        ] {
            assert!(matches!(serde_json::from_str(line), Ok(OutLine::Other)));
        }
        let block = r#"{"type":"redacted_thinking","data":"x"}"#;
        assert!(matches!(serde_json::from_str(block), Ok(WireBlock::Other)));
    }

    #[test]
    fn only_the_handshake_asks_for_no_query() {
        let handshake = serde_json::to_value(handshake_line()).unwrap();
        assert_eq!(handshake["type"], "user");
        assert_eq!(handshake["shouldQuery"], false);
        let input = serde_json::to_value(input_line(vec![])).unwrap();
        assert!(input.get("shouldQuery").is_none());
    }

    #[test]
    fn image_parts_round_trip_through_wire_blocks() {
        let part = Part::Image {
            media_type: "image/png".to_string(),
            data: "QQ==".to_string(),
        };
        let blocks = message_to_blocks(&GakodeMessage {
            role: gakode_contracts::Role::User,
            parts: vec![part],
        });
        let WireBlock::Image { source } = &blocks[0] else {
            panic!("expected an image block, got {:?}", blocks[0]);
        };
        assert_eq!(source.kind, "base64");
        assert_eq!(source.media_type, "image/png");
        assert_eq!(source.data, "QQ==");

        let Part::Image { media_type, data } = image_part(source.clone()) else {
            panic!("expected Part::Image");
        };
        assert_eq!(media_type, "image/png");
        assert_eq!(data, "QQ==");
    }
}
