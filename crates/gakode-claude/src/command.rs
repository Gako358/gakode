use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

pub struct CommandSpec<'a> {
    pub program: &'a str,
    pub cwd: &'a Path,
    pub prompt_file: &'a Path,
    pub model: &'a str,
    pub resume: Option<&'a str>,
    /// `None` for compaction, which offers no tools at all.
    pub mcp_config: Option<&'a Path>,
    pub effort: Option<&'a str>,
}

/// Builds the command line of IF-05, including the "probe" flags that are
/// unverified against the real program (R-4, S-3): `--strict-mcp-config`,
/// `--tools ""`, `--setting-sources ""`, `--allowedTools`, `--effort`.
///
/// `--tools ""`, `--setting-sources ""` and `--strict-mcp-config` apply even
/// without an MCP config (`compact()`, the doctor probe): otherwise claude
/// offers its own default tools and the account's claude.ai connectors, and
/// the fail-closed init check (`valid_init` with `expect_gateway = false`)
/// could never pass against a real binary.
pub fn build(spec: &CommandSpec<'_>) -> Command {
    let mut cmd = Command::new(spec.program);
    cmd.current_dir(spec.cwd)
        .arg("-p")
        .arg("--input-format")
        .arg("stream-json")
        .arg("--output-format")
        .arg("stream-json")
        .arg("--verbose")
        .arg("--include-partial-messages")
        .arg("--system-prompt-file")
        .arg(spec.prompt_file)
        .arg("--model")
        .arg(spec.model)
        .arg("--tools")
        .arg("")
        .arg("--setting-sources")
        .arg("")
        .arg("--strict-mcp-config");
    if let Some(id) = spec.resume {
        cmd.arg("--resume").arg(id);
    }
    if let Some(mcp_config) = spec.mcp_config {
        cmd.arg("--mcp-config")
            .arg(mcp_config)
            .arg("--allowedTools")
            .arg("mcp__gakode__*");
    }
    if let Some(effort) = spec.effort {
        cmd.arg("--effort").arg(effort);
    }
    cmd.env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env("MCP_TOOL_TIMEOUT", "2100000")
        .env("ENABLE_TOOL_SEARCH", "false")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_anthropic_credentials_and_sets_a_non_project_cwd() {
        let project_root = Path::new("/home/user/Projects/some-project");
        let claude_cwd = Path::new("/tmp/gakode-state/claude/c-example");
        let prompt_file = Path::new("/tmp/gakode-state/claude/c-example/prompt");

        let spec = CommandSpec {
            program: "claude",
            cwd: claude_cwd,
            prompt_file,
            model: "claude-haiku-4-5-20251001",
            resume: None,
            mcp_config: None,
            effort: None,
        };
        let cmd = build(&spec);
        let std_cmd = cmd.as_std();

        let envs: std::collections::HashMap<_, _> = std_cmd.get_envs().collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new("ANTHROPIC_API_KEY")),
            Some(&None)
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("ANTHROPIC_AUTH_TOKEN")),
            Some(&None)
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("MCP_TOOL_TIMEOUT")),
            Some(&Some(std::ffi::OsStr::new("2100000")))
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("ENABLE_TOOL_SEARCH")),
            Some(&Some(std::ffi::OsStr::new("false")))
        );

        assert_eq!(std_cmd.get_current_dir(), Some(claude_cwd));
        assert_ne!(std_cmd.get_current_dir(), Some(project_root));
    }

    #[test]
    fn omits_mcp_flags_but_still_empties_the_tool_list_when_no_mcp_config_is_given() {
        let spec = CommandSpec {
            program: "claude",
            cwd: Path::new("/tmp/gakode-state/claude/c-compact"),
            prompt_file: Path::new("/tmp/gakode-state/claude/c-compact/prompt"),
            model: "claude-haiku-4-5-20251001",
            resume: None,
            mcp_config: None,
            effort: None,
        };
        let cmd = build(&spec);
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert!(!args.contains(&std::ffi::OsStr::new("--mcp-config")));
        assert!(!args.contains(&std::ffi::OsStr::new("--allowedTools")));
        // Without these, claude's own default tools and connectors would never
        // be empty and compact()/the doctor probe could never pass init.
        assert!(args.contains(&std::ffi::OsStr::new("--strict-mcp-config")));
        assert!(args.contains(&std::ffi::OsStr::new("--tools")));
        assert!(args.contains(&std::ffi::OsStr::new("--setting-sources")));
    }
}
