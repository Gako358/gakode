mod common;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gakode_contracts::HookInput;
use gakode_core::config::{ApprovalMode, HookDef, HookKind, HookWhen};
use gakode_exec::Hooks;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn hook(command: PathBuf, fail_closed: bool, timeout_ms: u64) -> HookDef {
    HookDef {
        kind: HookKind::PreToolCall,
        matcher: None,
        command: vec![command.to_string_lossy().into_owned()],
        timeout_ms,
        fail_closed,
        when: HookWhen::Always,
    }
}

fn input() -> HookInput {
    HookInput {
        session_id: "p-test".to_string(),
        chat_id: "c-test".to_string(),
        parent_chat_id: None,
        agent: "lead".to_string(),
        tool: Some("gakode__shell_command".to_string()),
        tool_name: Some("shell_command".to_string()),
        server: Some("gakode".to_string()),
        tool_call_id: Some("t-test".to_string()),
        tool_input: None,
        tool_response: None,
        follow_up_active: false,
    }
}

#[tokio::test]
async fn exit_zero_parses_the_json_approval() {
    let dir = common::temp_dir();
    let cmd = script(
        &dir,
        "allow.sh",
        "cat >/dev/null; echo '{\"approval\":\"allow\"}'",
    );
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, false, 2000));
    let hooks = Hooks::new(defs, false).unwrap();

    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert_eq!(outcome.approval, Some(ApprovalMode::Allow));
    assert!(outcome.notices.is_empty());
}

#[tokio::test]
async fn exit_two_rejects_with_the_stderr_reason() {
    let dir = common::temp_dir();
    let cmd = script(&dir, "deny.sh", "cat >/dev/null; echo 'nope' 1>&2; exit 2");
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, false, 2000));
    let hooks = Hooks::new(defs, false).unwrap();

    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert_eq!(outcome.approval, Some(ApprovalMode::Deny));
    assert_eq!(outcome.reject.as_deref(), Some("nope"));
}

#[tokio::test]
async fn other_exit_code_is_a_notice_when_not_fail_closed() {
    let dir = common::temp_dir();
    let cmd = script(&dir, "fail.sh", "cat >/dev/null; exit 1");
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, false, 2000));
    let hooks = Hooks::new(defs, false).unwrap();

    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert_eq!(outcome.approval, None);
    assert_eq!(outcome.notices.len(), 1);
}

#[tokio::test]
async fn other_exit_code_denies_when_fail_closed() {
    let dir = common::temp_dir();
    let cmd = script(&dir, "fail.sh", "cat >/dev/null; exit 1");
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, true, 2000));
    let hooks = Hooks::new(defs, false).unwrap();

    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert_eq!(outcome.approval, Some(ApprovalMode::Deny));
}

#[tokio::test]
async fn timeout_denies_when_fail_closed() {
    let dir = common::temp_dir();
    let cmd = script(&dir, "slow.sh", "cat >/dev/null; sleep 5");
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, true, 100));
    let hooks = Hooks::new(defs, false).unwrap();

    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert_eq!(outcome.approval, Some(ApprovalMode::Deny));
}

#[tokio::test]
async fn invalid_json_is_treated_as_a_failure() {
    let dir = common::temp_dir();
    let cmd = script(&dir, "bad.sh", "cat >/dev/null; echo 'not json'");
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, false, 2000));
    let hooks = Hooks::new(defs, false).unwrap();

    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert_eq!(outcome.approval, None);
    assert_eq!(outcome.notices.len(), 1);
}

#[tokio::test]
async fn hook_not_reading_stdin_does_not_block_or_fail() {
    let dir = common::temp_dir();
    let cmd = script(&dir, "ignore.sh", "exit 0");
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, false, 2000));
    let hooks = Hooks::new(defs, false).unwrap();
    let mut big_input = input();
    big_input.tool_response = Some("x".repeat(200_000));

    let start = Instant::now();
    let outcome = hooks.run(HookKind::PreToolCall, big_input).await;
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "must not block when the hook never reads a large stdin, took {:?}",
        start.elapsed()
    );
    assert_eq!(outcome.approval, None);
    assert!(
        outcome.notices.is_empty(),
        "exit 0 with no output must not be treated as a failure"
    );
}

#[tokio::test]
async fn a_hooks_children_die_at_its_timeout() {
    let dir = common::temp_dir();
    let pid_file = dir.join("pid");
    let body = format!(
        "trap '' TERM; echo $$ > {}; while :; do :; done",
        pid_file.display()
    );
    let cmd = script(&dir, "stuck.sh", &body);
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, true, 100));
    let hooks = Hooks::new(defs, false).unwrap();

    let start = Instant::now();
    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    let elapsed = start.elapsed();
    assert_eq!(outcome.approval, Some(ApprovalMode::Deny));
    assert!(
        elapsed < Duration::from_secs(6),
        "the hook call must still return, took {elapsed:?}"
    );

    tokio::time::sleep(Duration::from_millis(200)).await;
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !common::alive(pid),
        "the hook's own process must be dead after its timeout"
    );
}

#[tokio::test]
async fn hook_output_is_bounded() {
    let dir = common::temp_dir();
    let cmd = script(
        &dir,
        "chatty.sh",
        "cat >/dev/null; head -c 2000000 /dev/zero | tr '\\0' x",
    );
    let mut defs = BTreeMap::new();
    defs.insert("h".to_string(), hook(cmd, false, 5000));
    let hooks = Hooks::new(defs, false).unwrap();

    let start = Instant::now();
    let outcome = hooks.run(HookKind::PreToolCall, input()).await;
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "a chatty hook must not slow the call down, took {:?}",
        start.elapsed()
    );
    assert_eq!(outcome.approval, None);
    assert_eq!(
        outcome.notices.len(),
        1,
        "2MB of non-JSON output is still a single bounded failure notice"
    );
}

#[tokio::test]
async fn matcher_never_matches_only_part_of_a_name() {
    let dir = common::temp_dir();
    let cmd = script(
        &dir,
        "deny.sh",
        "cat >/dev/null; echo '{\"approval\":\"deny\"}'",
    );
    let mut defs = BTreeMap::new();
    defs.insert(
        "h".to_string(),
        HookDef {
            matcher: Some("gakode__git".to_string()),
            ..hook(cmd, false, 2000)
        },
    );
    let hooks = Hooks::new(defs, false).unwrap();

    let mut exact = input();
    exact.tool = Some("gakode__git".to_string());
    assert_eq!(
        hooks.run(HookKind::PreToolCall, exact).await.approval,
        Some(ApprovalMode::Deny)
    );

    let mut suffix = input();
    suffix.tool = Some("gakode__git_status".to_string());
    assert_eq!(
        hooks.run(HookKind::PreToolCall, suffix).await.approval,
        None,
        "a longer name must not match a shorter matcher"
    );

    let mut smuggled = input();
    smuggled.tool = Some("gakode__git\nrm -rf /".to_string());
    assert_eq!(
        hooks.run(HookKind::PreToolCall, smuggled).await.approval,
        None,
        "a trailing newline must not let a shorter prefix satisfy the matcher"
    );
}
