use std::path::Path;

use serde_json::Value;

use crate::protocol::MCP_SERVER_NAME;

/// The `--mcp-config FILE` content: one server, `gakode`, whose command runs the
/// bridge against the turn's 0600 socket (IF-05).
pub fn render(self_exe: &Path, socket: &Path) -> Value {
    serde_json::json!({
        "mcpServers": {
            MCP_SERVER_NAME: {
                "command": self_exe.to_string_lossy(),
                "args": ["mcp-bridge", socket.to_string_lossy()],
            }
        }
    })
}
