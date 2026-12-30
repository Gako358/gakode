use std::collections::BTreeMap;

use fancy_regex::Regex;
use gakode_core::config::{ApprovalConfig, ToolRule};
use serde_json::Value;

use crate::error::PolicyError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Deny,
    Ask,
    Allow,
    None,
}

/// Tool names (without the `gakode__` prefix) confined to their declared paths that the
/// gateway may run without a matching rule. See IF-06 "Decision order" step 8.
pub const DEFAULT_ALLOW: &[&str] = &[
    "read_file",
    "directory_tree",
    "grep",
    "view_image",
    "preview_file_change",
    "bg_job",
    "skill",
    "task",
    "ask_user",
    "spawn_agent",
    "compact_chat",
];

struct CompiledRule {
    tool: String,
    matchers: BTreeMap<String, Vec<Regex>>,
}

pub struct Approvals {
    deny: Vec<CompiledRule>,
    ask: Vec<CompiledRule>,
    allow: Vec<CompiledRule>,
}

impl Approvals {
    pub fn new(cfg: &ApprovalConfig) -> Result<Self, PolicyError> {
        Ok(Self {
            deny: compile_rules(&cfg.deny, true)?,
            ask: compile_rules(&cfg.ask, true)?,
            allow: compile_rules(&cfg.allow, false)?,
        })
    }

    pub fn rule(&self, tool: &str, args: &Value) -> Rule {
        if eval_rules(&self.deny, tool, args, false) {
            return Rule::Deny;
        }
        if eval_rules(&self.ask, tool, args, false) {
            return Rule::Ask;
        }
        if eval_rules(&self.allow, tool, args, true) {
            return Rule::Allow;
        }
        Rule::None
    }
}

fn compile_rules(
    rules: &BTreeMap<String, ToolRule>,
    dot_all: bool,
) -> Result<Vec<CompiledRule>, PolicyError> {
    rules
        .iter()
        .map(|(tool, rule)| {
            let matchers = rule
                .args_matchers
                .iter()
                .map(|(arg, patterns)| {
                    let compiled = patterns
                        .iter()
                        .map(|pattern| compile_pattern(pattern, dot_all))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok((arg.clone(), compiled))
                })
                .collect::<Result<BTreeMap<_, _>, PolicyError>>()?;
            Ok(CompiledRule {
                tool: tool.clone(),
                matchers,
            })
        })
        .collect()
}

fn compile_pattern(pattern: &str, dot_all: bool) -> Result<Regex, PolicyError> {
    // Patterns always match the whole argument value, never a substring (IF-06 "Pattern
    // rules"). Deny and ask additionally run with DOTALL so `.` can span a newline.
    let anchored = if dot_all {
        format!("(?s)^(?:{pattern})$")
    } else {
        format!("^(?:{pattern})$")
    };
    Regex::new(&anchored).map_err(|e| PolicyError::Regex(pattern.to_string(), e.to_string()))
}

fn eval_rules(rules: &[CompiledRule], tool: &str, args: &Value, is_allow: bool) -> bool {
    rules
        .iter()
        .filter(|rule| rule.tool == tool)
        .any(|rule| rule_matches(rule, args, is_allow))
}

fn rule_matches(rule: &CompiledRule, args: &Value, is_allow: bool) -> bool {
    if rule.matchers.is_empty() {
        return true;
    }
    rule.matchers
        .iter()
        .all(|(arg, patterns)| arg_matches(args, arg, patterns, is_allow))
}

fn arg_matches(args: &Value, arg: &str, patterns: &[Regex], is_allow: bool) -> bool {
    let Some(value) = args.get(arg) else {
        return false;
    };
    let text = value_text(value);
    // Closes the upstream hole where a negated character class also matches a newline,
    // letting a second line hide another command behind an allow rule.
    if is_allow && has_disallowed_control(&text) {
        return false;
    }
    patterns
        .iter()
        .any(|pattern| match pattern.is_match(&text) {
            Ok(matched) => matched,
            Err(_) => !is_allow,
        })
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn has_disallowed_control(text: &str) -> bool {
    text.chars().any(|c| c.is_control() && c != '\t')
}
