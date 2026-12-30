mod bridge;
mod call_registry;
mod command;
mod doctor;
mod mcp_config;
mod mcp_server;
mod process;
mod protocol;
mod turn;

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

use async_trait::async_trait;
use gakode_contracts::{ModelError, ToolGateway, TurnEngine, TurnEvent, TurnInput, TurnOutcome};
use gakode_core::Paths;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use gakode_contracts::Check;

fn resolve_program<'a>(requested: &'a str, bundled: Option<&'a str>) -> &'a str {
    if requested == "claude" {
        bundled.unwrap_or(requested)
    } else {
        requested
    }
}

/// Runs `claude` with only gakode's tools, through an MCP server on a 0600
/// socket and a bridge the program spawns itself (IF-05, D-08, M1-AC-10).
pub struct ClaudeCodeEngine {
    paths: Paths,
    self_exe: PathBuf,
}

impl ClaudeCodeEngine {
    pub fn new(paths: Paths, self_exe: PathBuf) -> Self {
        Self { paths, self_exe }
    }
}

#[async_trait]
impl TurnEngine for ClaudeCodeEngine {
    async fn run_turn(
        &self,
        input: TurnInput,
        gateway: Arc<dyn ToolGateway>,
        events: mpsc::Sender<TurnEvent>,
        cancel: CancellationToken,
    ) -> TurnOutcome {
        turn::run_turn(&self.paths, &self.self_exe, input, gateway, events, cancel).await
    }

    async fn compact(
        &self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<String, ModelError> {
        turn::compact(&self.paths, &self.self_exe, input, cancel).await
    }
}

/// Runs `claude auth login` in this terminal. gakode never reads or stores
/// the resulting credentials (D-08).
pub async fn login(program: &str) -> io::Result<ExitStatus> {
    doctor::login(resolve_program(
        program,
        option_env!("GAKODE_BUNDLED_CLAUDE"),
    ))
    .await
}

pub async fn check(program: &str, paths: &Paths, self_exe: &Path, probe: bool) -> Vec<Check> {
    doctor::check(
        resolve_program(program, option_env!("GAKODE_BUNDLED_CLAUDE")),
        paths,
        self_exe,
        probe,
    )
    .await
}

/// `gakode mcp-bridge SOCKET`: copies stdin and stdout, nothing else.
pub async fn run_bridge(socket: &Path) -> io::Result<()> {
    bridge::run(socket).await
}

#[cfg(test)]
mod tests {
    use super::resolve_program;

    #[test]
    fn resolve_program_selection_table() {
        let bundled = Some("/nix/store/fake-claude/bin/claude");

        assert_eq!(resolve_program("claude", None), "claude");
        assert_eq!(
            resolve_program("claude", bundled),
            "/nix/store/fake-claude/bin/claude"
        );
        assert_eq!(resolve_program("custom-claude", bundled), "custom-claude");
        assert_eq!(
            resolve_program("/nonexistent/gakode-claude-test-program", bundled),
            "/nonexistent/gakode-claude-test-program"
        );
    }
}
