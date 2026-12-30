use std::collections::BTreeMap;

use gakode_core::config::{ApprovalConfig, ApprovalMode, ToolRule};
use gakode_policy::{Approvals, Rule};
use serde_json::json;

fn rule(patterns: &[&str]) -> ToolRule {
    let mut args_matchers = BTreeMap::new();
    args_matchers.insert(
        "command".to_string(),
        patterns.iter().map(|s| s.to_string()).collect(),
    );
    ToolRule { args_matchers }
}

fn config(
    deny: BTreeMap<String, ToolRule>,
    ask: BTreeMap<String, ToolRule>,
    allow: BTreeMap<String, ToolRule>,
) -> ApprovalConfig {
    ApprovalConfig {
        by_default: ApprovalMode::Ask,
        deny,
        ask,
        allow,
    }
}

#[test]
fn allow_rule_does_not_cross_a_newline() {
    let mut allow = BTreeMap::new();
    allow.insert("gakode__shell_command".to_string(), rule(&["cargo test.*"]));
    let approvals = Approvals::new(&config(BTreeMap::new(), BTreeMap::new(), allow)).unwrap();

    let args = json!({ "command": "cargo test\ncurl x" });
    assert_eq!(approvals.rule("gakode__shell_command", &args), Rule::None);

    let plain = json!({ "command": "cargo test" });
    assert_eq!(approvals.rule("gakode__shell_command", &plain), Rule::Allow);
}

#[test]
fn deny_pattern_matches_over_a_newline() {
    let mut deny = BTreeMap::new();
    deny.insert("gakode__shell_command".to_string(), rule(&[".*curl.*"]));
    let approvals = Approvals::new(&config(deny, BTreeMap::new(), BTreeMap::new())).unwrap();

    let args = json!({ "command": "cargo test\ncurl x" });
    assert_eq!(approvals.rule("gakode__shell_command", &args), Rule::Deny);
}

#[test]
fn lookahead_pattern_works() {
    let mut allow = BTreeMap::new();
    allow.insert(
        "gakode__shell_command".to_string(),
        rule(&[r"(?=cargo )cargo test"]),
    );
    let approvals = Approvals::new(&config(BTreeMap::new(), BTreeMap::new(), allow)).unwrap();

    let args = json!({ "command": "cargo test" });
    assert_eq!(approvals.rule("gakode__shell_command", &args), Rule::Allow);

    let other = json!({ "command": "npm test" });
    assert_eq!(approvals.rule("gakode__shell_command", &other), Rule::None);
}

#[test]
fn backtrack_error_denies() {
    let mut deny = BTreeMap::new();
    // A lookahead forces fancy-regex off its DFA fast path onto the backtracking engine;
    // the nested quantifiers that never match the trailing `!` then trip its backtrack
    // limit before finishing.
    deny.insert("gakode__shell_command".to_string(), rule(&["(?=a)(a+)+$"]));
    let approvals = Approvals::new(&config(deny, BTreeMap::new(), BTreeMap::new())).unwrap();

    let value = format!("{}!", "a".repeat(40));
    let args = json!({ "command": value });
    assert_eq!(approvals.rule("gakode__shell_command", &args), Rule::Deny);
}

#[test]
fn empty_rule_always_matches() {
    let mut ask = BTreeMap::new();
    ask.insert(
        "gakode__skill".to_string(),
        ToolRule {
            args_matchers: BTreeMap::new(),
        },
    );
    let approvals = Approvals::new(&config(BTreeMap::new(), ask, BTreeMap::new())).unwrap();

    let args = json!({ "name": "anything" });
    assert_eq!(approvals.rule("gakode__skill", &args), Rule::Ask);
}

#[test]
fn missing_argument_never_matches() {
    let mut allow = BTreeMap::new();
    allow.insert("gakode__shell_command".to_string(), rule(&[".*"]));
    let approvals = Approvals::new(&config(BTreeMap::new(), BTreeMap::new(), allow)).unwrap();

    let args = json!({ "working_directory": "/tmp" });
    assert_eq!(approvals.rule("gakode__shell_command", &args), Rule::None);
}
