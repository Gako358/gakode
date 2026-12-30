mod common;

use std::time::Duration;

use gakode_contracts::{ToolCall, ToolContent, ToolDisplay, ToolStatus};
use gakode_core::{CallId, ChatId};
use gakode_exec::Exec;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn call(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: String::new(),
        name: name.to_string(),
        args,
    }
}

fn text_of(result: &gakode_contracts::ToolResult) -> String {
    match &result.content[0] {
        ToolContent::Text { text } => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    }
}

#[tokio::test]
async fn working_directory_is_resolved_relative_to_the_root() {
    let dir = common::temp_dir();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/marker"), b"hi").unwrap();
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call(
        "gakode__shell_command",
        json!({"command": "ls", "working_directory": "sub"}),
    );
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Ok);
    assert!(text_of(&result).contains("marker"));
}

#[tokio::test]
async fn missing_working_directory_gives_a_clear_error() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call(
        "gakode__shell_command",
        json!({"command": "ls", "working_directory": "does-not-exist"}),
    );
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Error);
    let text = text_of(&result);
    assert!(
        text.contains("does-not-exist"),
        "the error should name the missing directory: {text}"
    );
}

#[tokio::test]
async fn the_call_shows_exec_display_and_a_nonzero_exit_is_visible_to_the_model() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call("gakode__shell_command", json!({"command": "exit 7"}));
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Ok);
    match result.display {
        Some(ToolDisplay::Exec { exit_code, .. }) => assert_eq!(exit_code, Some(7)),
        other => panic!("expected an Exec display, got {other:?}"),
    }
    assert!(
        text_of(&result).contains('7'),
        "the exit code must be visible in the content sent to the model: {}",
        text_of(&result)
    );
}

#[tokio::test]
async fn foreground_progress_is_throttled() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call("gakode__shell_command", json!({"command": "sleep 0.9"}));
    let (tx, mut rx) = mpsc::channel(32);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Ok);
    let mut count = 0;
    while rx.try_recv().is_ok() {
        count += 1;
    }
    assert!(
        (1..=4).contains(&count),
        "expected a few throttled progress messages for a ~0.9s command, got {count}"
    );
}

#[tokio::test]
async fn git_runs_a_real_command_in_the_root() {
    let dir = common::temp_dir();
    let status = std::process::Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(&dir)
        .status()
        .expect("git must be available to run this test");
    assert!(status.success(), "git init failed");
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call("gakode__git", json!({"command": "git status"}));
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Ok);
    match result.display {
        Some(ToolDisplay::Exec { exit_code, .. }) => assert_eq!(exit_code, Some(0)),
        other => panic!("expected an Exec display, got {other:?}"),
    }
}

#[tokio::test]
async fn git_refuses_a_command_that_does_not_start_with_git_or_gh() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call("gakode__git", json!({"command": "status"}));
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Error);
}

#[tokio::test]
async fn git_refuses_a_second_command_after_a_separator() {
    let dir = common::temp_dir();
    let marker = dir.join("pwned");
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    for command in [
        format!("status; touch {}", marker.display()),
        format!("status && touch {}", marker.display()),
        format!("status | touch {}", marker.display()),
        format!("status\ntouch {}", marker.display()),
    ] {
        let c = call("gakode__git", json!({"command": command}));
        let (tx, _rx) = mpsc::channel(4);
        let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
        assert_eq!(result.status, ToolStatus::Error, "command: {command}");
    }
    assert!(!marker.exists(), "the second command must never have run");
}

#[tokio::test]
async fn shell_command_shows_partial_output_on_timeout() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call(
        "gakode__shell_command",
        json!({"command": "echo partial; sleep 5", "timeout": 200}),
    );
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Error);
    let text = text_of(&result);
    assert!(
        text.contains("partial"),
        "partial output must still be shown: {text}"
    );
    assert!(
        text.contains("timed out"),
        "the message must explain why: {text}"
    );
}

#[tokio::test]
async fn shell_command_shows_partial_output_on_cancel() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call(
        "gakode__shell_command",
        json!({"command": "echo partial; sleep 5"}),
    );
    let cancel = CancellationToken::new();
    let delayed = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        delayed.cancel();
    });
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(&chat, &c, tx, cancel).await;
    assert_eq!(result.status, ToolStatus::Cancelled);
    let text = text_of(&result);
    assert!(
        text.contains("partial"),
        "partial output must still be shown: {text}"
    );
    assert!(
        text.contains("cancelled"),
        "the message must explain why: {text}"
    );
}

#[tokio::test]
async fn shell_command_timing_still_kills_the_group_without_progress_hanging_it() {
    // Guards against the progress-ticker loop accidentally delaying
    // timeout/cancel delivery.
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir,
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let c = call(
        "gakode__shell_command",
        json!({"command": "sleep 5", "timeout": 200}),
    );
    let (tx, _rx) = mpsc::channel(4);
    let start = std::time::Instant::now();
    let result = exec.call(&chat, &c, tx, CancellationToken::new()).await;
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(result.status, ToolStatus::Error);
}
