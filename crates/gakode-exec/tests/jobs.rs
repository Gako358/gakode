mod common;

use std::time::Duration;

use gakode_contracts::{ToolCall, ToolContent, ToolStatus};
use gakode_core::{CallId, ChatId};
use gakode_exec::Exec;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn shell_call(command: impl Into<serde_json::Value>) -> ToolCall {
    ToolCall {
        id: CallId::new(),
        provider_id: String::new(),
        name: "gakode__shell_command".to_string(),
        args: command.into(),
    }
}

fn bg_job_call(action: &str, job_id: Option<&str>) -> ToolCall {
    let mut args = json!({"action": action});
    if let Some(id) = job_id {
        args["job_id"] = json!(id);
    }
    ToolCall {
        id: CallId::new(),
        provider_id: String::new(),
        name: "gakode__bg_job".to_string(),
        args,
    }
}

async fn start_background_job(
    exec: &Exec,
    chat: &ChatId,
    command: &str,
    description: &str,
) -> String {
    let call = shell_call(json!({"command": command, "background": description}));
    let (tx, _rx) = mpsc::channel(4);
    let result = exec.call(chat, &call, tx, CancellationToken::new()).await;
    assert_eq!(result.status, ToolStatus::Ok);
    let text = match &result.content[0] {
        ToolContent::Text { text } => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    };
    text.split(": ")
        .next()
        .unwrap()
        .trim_start_matches("Started background job ")
        .to_string()
}

#[tokio::test]
async fn background_job_survives_the_call_and_dies_with_end_chat() {
    let dir = common::temp_dir();
    let out_file = dir.join("out");
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let command = format!(
        "echo start >> {0}; sleep 5; echo done >> {0}",
        out_file.display()
    );
    let _ = start_background_job(&exec, &chat, &command, "long task").await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    let during = std::fs::read_to_string(&out_file).expect("the job started");
    assert!(during.contains("start"));
    assert!(
        !during.contains("done"),
        "the job finished before it should have"
    );

    exec.end_chat(&chat).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let after = std::fs::read_to_string(&out_file).unwrap();
    assert!(
        !after.contains("done"),
        "end_chat should have killed the job first"
    );
}

#[tokio::test]
async fn read_output_returns_only_new_output_and_the_exit_code_is_reported() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat = ChatId::new();
    let id = start_background_job(
        &exec,
        &chat,
        "echo A; sleep 0.4; echo B; exit 7",
        "two steps",
    )
    .await;

    tokio::time::sleep(Duration::from_millis(150)).await;
    let (tx1, _rx1) = mpsc::channel(4);
    let first = exec
        .call(
            &chat,
            &bg_job_call("read_output", Some(&id)),
            tx1,
            CancellationToken::new(),
        )
        .await;
    let first_text = match &first.content[0] {
        ToolContent::Text { text } => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    };
    assert!(first_text.contains('A'));
    assert!(!first_text.contains('B'), "B has not been written yet");

    tokio::time::sleep(Duration::from_millis(500)).await;
    let (tx2, _rx2) = mpsc::channel(4);
    let second = exec
        .call(
            &chat,
            &bg_job_call("read_output", Some(&id)),
            tx2,
            CancellationToken::new(),
        )
        .await;
    let second_text = match &second.content[0] {
        ToolContent::Text { text } => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    };
    assert!(
        !second_text.contains('A'),
        "A must not be returned again: {second_text}"
    );
    assert!(second_text.contains('B'));

    let (tx3, _rx3) = mpsc::channel(4);
    let listing = exec
        .call(
            &chat,
            &bg_job_call("list", None),
            tx3,
            CancellationToken::new(),
        )
        .await;
    let listing_text = match &listing.content[0] {
        ToolContent::Text { text } => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    };
    assert!(
        listing_text.contains("exit 7"),
        "the job's exit code must be reported: {listing_text}"
    );
}

#[tokio::test]
async fn job_output_is_bounded_in_memory() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1000,
    );
    let chat = ChatId::new();
    let id = start_background_job(
        &exec,
        &chat,
        "head -c 50000 /dev/zero | tr '\\0' x",
        "chatty job",
    )
    .await;

    tokio::time::sleep(Duration::from_millis(500)).await;
    let (tx, _rx) = mpsc::channel(4);
    let result = exec
        .call(
            &chat,
            &bg_job_call("read_output", Some(&id)),
            tx,
            CancellationToken::new(),
        )
        .await;
    let text = match &result.content[0] {
        ToolContent::Text { text } => text.clone(),
        other => panic!("expected text content, got {other:?}"),
    };
    assert!(
        text.len() < 5000,
        "50000 bytes of output must be bounded well below that, got {} bytes",
        text.len()
    );
}

#[tokio::test]
async fn a_job_from_one_chat_cannot_be_read_or_killed_by_another() {
    let dir = common::temp_dir();
    let exec = Exec::new(
        dir.clone(),
        vec!["/bin/sh".to_string(), "-c".to_string()],
        1_000_000,
    );
    let chat_a = ChatId::new();
    let chat_b = ChatId::new();
    let id = start_background_job(&exec, &chat_a, "sleep 5", "isolation test").await;

    let (tx_read, _rx_read) = mpsc::channel(4);
    let read_result = exec
        .call(
            &chat_b,
            &bg_job_call("read_output", Some(&id)),
            tx_read,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(read_result.status, ToolStatus::Error);

    let (tx_kill, _rx_kill) = mpsc::channel(4);
    let kill_result = exec
        .call(
            &chat_b,
            &bg_job_call("kill", Some(&id)),
            tx_kill,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(kill_result.status, ToolStatus::Error);

    exec.end_chat(&chat_a).await;
}
