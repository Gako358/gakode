use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Command line of the worker. Jailed: `<launcher> --root R -- <worker> --config-file F`.
/// Unjailed: `<worker>` without arguments.
#[derive(Debug, Clone, Default)]
pub struct Args {
    pub config_file: Option<PathBuf>,
}

impl Args {
    pub fn parse(argv: impl Iterator<Item = String>) -> Self {
        let mut config_file = None;
        let mut argv = argv.skip(1);
        while let Some(arg) = argv.next() {
            if arg == "--config-file" {
                config_file = argv.next().map(PathBuf::from);
            }
        }
        Self { config_file }
    }
}

/// `worker-config.json`, built by M1-T23 and filtered by the launcher (M1-T24).
#[derive(Debug, Clone, Deserialize)]
pub struct WorkerConfig {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub shell: Vec<String>,
    #[serde(rename = "mcpServers")]
    pub mcp_servers: BTreeMap<String, serde_json::Value>,
}

impl WorkerConfig {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

/// Unjailed agent commands run through `bash` resolved from `PATH` (the same lookup
/// `Command::new` does for a bare program name), never the user's login `$SHELL`: the
/// hooks, prompts and shell-command examples gakode ships assume POSIX `sh` syntax,
/// but a user's login shell (fish, for example) is not POSIX-compatible. IF-10 only
/// fixes the *jailed* shell (from `worker-config.json`); the unjailed default is the
/// worker's own choice. `gakode_exec::Exec` just prepends this to a script and spawns
/// `argv[0]` via `Command::new`, so this needs no change on that side.
pub fn default_shell() -> Vec<String> {
    vec!["bash".to_string(), "-c".to_string()]
}

pub fn jail_mcp_socket(name: &str) -> PathBuf {
    PathBuf::from(format!("/run/gakode-jail/mcp/{name}.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `unsafe_code` is forbidden workspace-wide, so this cannot also simulate a
    /// non-POSIX `$SHELL` via `std::env::set_var` (unsafe since edition 2024); the
    /// `bash`-from-`PATH` end-to-end behaviour (not just this constant) is proven by
    /// gakode-worker's own `shell_command_uses_posix_bash_not_the_login_shell` test.
    #[test]
    fn default_shell_is_bash_with_c_not_a_login_shell_path() {
        assert_eq!(default_shell(), vec!["bash".to_string(), "-c".to_string()]);
    }
}
