use gakode_contracts::AgentDef;
use gakode_core::config::ApprovalMode;
use serde_json::Value;

pub const GAKODE_PREFIX: &str = "gakode__";

pub enum Decided {
    Run { confine: bool },
    Ask { reason: Option<String> },
    Deny { reason: Option<String> },
}

pub fn bare_name(full: &str) -> &str {
    full.strip_prefix(GAKODE_PREFIX).unwrap_or(full)
}

pub fn canonical_tool_name(name: &str) -> String {
    if name.contains("__") {
        name.to_string()
    } else {
        format!("{GAKODE_PREFIX}{name}")
    }
}

pub fn is_disabled(agent: &AgentDef, full_name: &str) -> bool {
    agent
        .disabled_tools
        .iter()
        .any(|d| canonical_tool_name(d) == full_name)
}

pub fn is_edit_tool(full_name: &str) -> bool {
    matches!(
        bare_name(full_name),
        "write_file" | "edit_file" | "move_file"
    )
}

pub fn is_remember_exact(full_name: &str) -> bool {
    matches!(bare_name(full_name), "shell_command" | "git")
}

pub fn command_arg(args: &Value) -> Option<String> {
    args.get("command")
        .and_then(Value::as_str)
        .map(String::from)
}

pub fn default_allow_contains(full_name: &str) -> bool {
    gakode_policy::DEFAULT_ALLOW.contains(&bare_name(full_name))
}

pub fn by_default(mode: &ApprovalMode) -> Decided {
    match mode {
        ApprovalMode::Allow => Decided::Run { confine: false },
        ApprovalMode::Ask => Decided::Ask { reason: None },
        ApprovalMode::Deny => Decided::Deny { reason: None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_name_strips_prefix() {
        assert_eq!(bare_name("gakode__read_file"), "read_file");
        assert_eq!(bare_name("nix__cargo"), "nix__cargo");
    }

    #[test]
    fn canonical_tool_name_prefixes_bare_names() {
        assert_eq!(canonical_tool_name("read_file"), "gakode__read_file");
        assert_eq!(canonical_tool_name("nix__cargo"), "nix__cargo");
    }

    #[test]
    fn is_edit_tool_matches_only_edit_tools() {
        assert!(is_edit_tool("gakode__write_file"));
        assert!(is_edit_tool("gakode__edit_file"));
        assert!(is_edit_tool("gakode__move_file"));
        assert!(!is_edit_tool("gakode__read_file"));
    }

    #[test]
    fn is_remember_exact_matches_shell_and_git_only() {
        assert!(is_remember_exact("gakode__shell_command"));
        assert!(is_remember_exact("gakode__git"));
        assert!(!is_remember_exact("gakode__write_file"));
    }

    #[test]
    fn command_arg_reads_the_command_key() {
        let args = serde_json::json!({"command": "ls -la"});
        assert_eq!(command_arg(&args).as_deref(), Some("ls -la"));
        assert_eq!(command_arg(&serde_json::json!({})), None);
    }

    #[test]
    fn default_allow_contains_checks_the_bare_name() {
        assert!(default_allow_contains("gakode__read_file"));
        assert!(!default_allow_contains("gakode__shell_command"));
    }

    #[test]
    fn by_default_maps_every_mode() {
        assert!(matches!(
            by_default(&ApprovalMode::Allow),
            Decided::Run { confine: false }
        ));
        assert!(matches!(
            by_default(&ApprovalMode::Ask),
            Decided::Ask { .. }
        ));
        assert!(matches!(
            by_default(&ApprovalMode::Deny),
            Decided::Deny { .. }
        ));
    }
}
