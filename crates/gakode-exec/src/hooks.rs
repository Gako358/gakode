use std::collections::BTreeMap;
use std::time::Duration;

use fancy_regex::Regex;
use gakode_contracts::{HookInput, HookOutcome};
use gakode_core::config::{ApprovalMode, HookDef, HookKind, HookWhen};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::ExecError;
use crate::process::{RunOutcome, run_capturing};

/// Hard cap on how many bytes of a hook's stdout/stderr we keep in memory;
/// IF-10's `output_bytes` is not available to `Hooks::new` (its signature is
/// fixed), so this is an internal constant rather than a configurable field.
const HOOK_OUTPUT_CAP: usize = 64 * 1024;

struct CompiledHook {
    name: String,
    def: HookDef,
    matcher: Option<Regex>,
}

pub struct Hooks {
    hooks: Vec<CompiledHook>,
    jailed: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawHookOutput {
    approval: Option<ApprovalMode>,
    follow_up: Option<String>,
    system_message: Option<String>,
    additional_context: Option<String>,
}

#[derive(Default)]
struct SingleResult {
    approval: Option<ApprovalMode>,
    reject: Option<String>,
    follow_up: Option<String>,
    system_message: Option<String>,
    additional_context: Option<String>,
    notice: Option<String>,
}

fn rank(mode: ApprovalMode) -> u8 {
    match mode {
        ApprovalMode::Allow => 1,
        ApprovalMode::Ask => 2,
        ApprovalMode::Deny => 3,
    }
}

impl Hooks {
    pub fn new(defs: BTreeMap<String, HookDef>, jailed: bool) -> Result<Self, ExecError> {
        let mut hooks = Vec::with_capacity(defs.len());
        for (name, def) in defs {
            // `\A`/`\z` anchor to the true start/end of the string, unlike
            // `^`/`$` which in some regex engines also match just before a
            // trailing newline - closing the same newline-smuggling gap
            // IF-06 calls out for approval patterns.
            let matcher = def
                .matcher
                .as_ref()
                .map(|pattern| Regex::new(&format!("\\A(?:{pattern})\\z")).map_err(Box::new))
                .transpose()
                .map_err(|source| ExecError::Matcher {
                    name: name.clone(),
                    source,
                })?;
            hooks.push(CompiledHook { name, def, matcher });
        }
        Ok(Self { hooks, jailed })
    }

    /// Runs every hook of `kind` whose `matcher` and `when` apply, and merges
    /// the results: deny beats ask, ask beats allow (IF-06 decision step 3).
    pub async fn run(&self, kind: HookKind, input: HookInput) -> HookOutcome {
        let mut outcome = HookOutcome::default();
        let mut best: Option<ApprovalMode> = None;
        let tool = input.tool.clone().unwrap_or_default();

        for hook in &self.hooks {
            if hook.def.kind != kind {
                continue;
            }
            let applies = match hook.def.when {
                HookWhen::Always => true,
                HookWhen::Jailed => self.jailed,
                HookWhen::Unjailed => !self.jailed,
            };
            if !applies {
                continue;
            }
            if let Some(matcher) = &hook.matcher
                && !matches!(matcher.is_match(&tool), Ok(true))
            {
                continue;
            }

            let single = run_one(hook, kind, &input).await;
            if let Some(mode) = single.approval
                && rank(mode) > best.map(rank).unwrap_or(0)
            {
                best = Some(mode);
            }
            if outcome.reject.is_none() {
                outcome.reject = single.reject;
            }
            if outcome.follow_up.is_none() {
                outcome.follow_up = single.follow_up;
            }
            if let Some(m) = single.system_message {
                outcome.system_messages.push(m);
            }
            if let Some(c) = single.additional_context {
                outcome.additional_context.push(c);
            }
            if let Some(n) = single.notice {
                outcome.notices.push(n);
            }
        }

        outcome.approval = best;
        outcome
    }
}

async fn run_one(hook: &CompiledHook, kind: HookKind, input: &HookInput) -> SingleResult {
    let mut object = match serde_json::to_value(input) {
        Ok(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    object.insert("hook_name".to_string(), Value::String(hook.name.clone()));
    object.insert(
        "hook_type".to_string(),
        serde_json::to_value(kind).unwrap_or(Value::Null),
    );
    let stdin = serde_json::to_vec(&Value::Object(object)).unwrap_or_default();
    let timeout = Duration::from_millis(hook.def.timeout_ms);
    let cancel = CancellationToken::new();

    match run_capturing(
        &hook.def.command,
        None,
        Some(&stdin),
        timeout,
        &cancel,
        Some(HOOK_OUTPUT_CAP),
    )
    .await
    {
        RunOutcome::Exited {
            code: Some(0),
            stdout,
            ..
        } => match parse_success(&stdout) {
            Ok(result) => result,
            Err(detail) => failure(hook, &detail),
        },
        RunOutcome::Exited {
            code: Some(2),
            stderr,
            ..
        } => SingleResult {
            approval: Some(ApprovalMode::Deny),
            reject: Some(String::from_utf8_lossy(&stderr).trim().to_string()),
            ..Default::default()
        },
        RunOutcome::Exited { code, stderr, .. } => failure(
            hook,
            &format!(
                "exited with {code:?}: {}",
                String::from_utf8_lossy(&stderr).trim()
            ),
        ),
        RunOutcome::TimedOut { .. } => failure(hook, "timed out"),
        RunOutcome::Cancelled { .. } => failure(hook, "cancelled"),
        RunOutcome::SpawnFailed(err) => failure(hook, &format!("failed to start: {err}")),
    }
}

fn parse_success(stdout: &[u8]) -> Result<SingleResult, String> {
    let text = std::str::from_utf8(stdout)
        .map_err(|err| err.to_string())?
        .trim();
    if text.is_empty() {
        return Ok(SingleResult::default());
    }
    serde_json::from_str::<RawHookOutput>(text)
        .map(|raw| SingleResult {
            approval: raw.approval,
            follow_up: raw.follow_up,
            system_message: raw.system_message,
            additional_context: raw.additional_context,
            ..Default::default()
        })
        .map_err(|err| format!("invalid JSON output: {err}"))
}

fn failure(hook: &CompiledHook, detail: &str) -> SingleResult {
    if hook.def.fail_closed {
        SingleResult {
            approval: Some(ApprovalMode::Deny),
            reject: Some(format!("hook {} failed: {detail}", hook.name)),
            ..Default::default()
        }
    } else {
        SingleResult {
            notice: Some(format!("hook {} failed: {detail}", hook.name)),
            ..Default::default()
        }
    }
}
