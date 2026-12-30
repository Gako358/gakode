mod common;

use common::*;
use gakode_contracts::testing::chat_summary;
use gakode_contracts::{
    AttentionBody, AttentionItem, ChatState, ClientRequest, PROTOCOL, QuestionOption, ServerFrame,
};
use gakode_core::{AttentionId, CallId, ChatId, ProjectId};
use gakode_daemon::{Notification, NotificationKind, Notifier};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct RecordingNotifier {
    seen: Mutex<Vec<Notification>>,
}

impl Notifier for RecordingNotifier {
    fn notify(&self, note: Notification) {
        self.seen.lock().unwrap().push(note);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn approval_item(chat: &str, project_tag: &str) -> AttentionItem {
    AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from_root(std::path::Path::new(&format!(
            "/tmp/gakode-notify-{project_tag}"
        ))),
        chat: ChatId::from(chat),
        root_chat: ChatId::from(chat),
        agent: "lead".to_string(),
        call: CallId::new(),
        at: now_ms(),
        body: AttentionBody::Approval {
            tool: "write_file".to_string(),
            args: Value::Null,
            preview: None,
            reason: None,
        },
    }
}

async fn wait_until(notifier: &Arc<RecordingNotifier>, want: usize) -> Vec<NotificationKind> {
    for _ in 0..150 {
        {
            let seen = notifier.seen.lock().unwrap();
            if seen.len() >= want {
                return seen.iter().map(|n| n.kind).collect();
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    notifier
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|n| n.kind)
        .collect()
}

#[tokio::test]
async fn each_notification_kind_fires_exactly_once() {
    let notifier = Arc::new(RecordingNotifier::default());
    let daemon = spawn_daemon("notify-kinds", notifier.clone()).await;

    let approval = approval_item("c-approve", "kinds-a");
    let question = AttentionItem {
        id: AttentionId::new(),
        project: approval.project.clone(),
        chat: ChatId::from("c-question"),
        root_chat: ChatId::from("c-question"),
        agent: "lead".to_string(),
        call: CallId::new(),
        at: now_ms(),
        body: AttentionBody::Question {
            question: "Continue?".to_string(),
            options: vec![QuestionOption {
                label: "Yes".to_string(),
                description: None,
            }],
            allow_freeform: false,
        },
    };
    daemon.attention.set(vec![approval, question]);

    let mut running = chat_summary("c-finish", ChatState::Thinking);
    running.turn_started = Some(now_ms() - 100_000);
    daemon.chats.set_chats(vec![running.clone()]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut finished = running.clone();
    finished.state = ChatState::Idle;
    daemon.chats.set_chats(vec![finished]);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut failing = chat_summary("c-fail", ChatState::Thinking);
    failing.turn_started = Some(now_ms());
    daemon
        .chats
        .set_chats(vec![running.clone(), failing.clone()]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut failed = failing.clone();
    failed.state = ChatState::Failed {
        message: "boom".to_string(),
    };
    daemon.chats.set_chats(vec![running, failed]);

    let kinds = wait_until(&notifier, 4).await;
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == NotificationKind::Approval)
            .count(),
        1
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == NotificationKind::Question)
            .count(),
        1
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == NotificationKind::Finished)
            .count(),
        1
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == NotificationKind::Failed)
            .count(),
        1
    );
}

#[tokio::test]
async fn an_active_focused_client_suppresses_the_notification_for_its_chat() {
    let notifier = Arc::new(RecordingNotifier::default());
    let daemon = spawn_daemon("notify-focus", notifier.clone()).await;

    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, PROTOCOL).await;
    let resp = request(
        &mut stream,
        1,
        ClientRequest::Focus {
            chat: Some(ChatId::from("c-focused")),
            active: true,
        },
    )
    .await;
    assert!(matches!(resp, ServerFrame::Response { .. }));

    daemon
        .attention
        .set(vec![approval_item("c-focused", "focus")]);

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(notifier.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_chat_that_was_only_starting_does_not_fire_a_finished_notification() {
    let notifier = Arc::new(RecordingNotifier::default());
    let daemon = spawn_daemon("notify-starting", notifier.clone()).await;

    // A chat that goes straight from Starting to Idle never actually ran a
    // turn, so it must not be reported as "finished".
    daemon
        .chats
        .set_chats(vec![chat_summary("c-new", ChatState::Starting)]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    daemon
        .chats
        .set_chats(vec![chat_summary("c-new", ChatState::Idle)]);

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        notifier.seen.lock().unwrap().is_empty(),
        "Starting -> Idle must not be reported as a finished turn"
    );
}

#[tokio::test]
async fn a_sub_agent_chats_failure_fires_a_failed_notification() {
    let notifier = Arc::new(RecordingNotifier::default());
    let daemon = spawn_daemon("notify-subagent-fail", notifier.clone()).await;

    let root = chat_summary("c-root", ChatState::Thinking);
    let mut sub = chat_summary("c-sub", ChatState::Thinking);
    sub.parent = Some(ChatId::from("c-root"));
    daemon.chats.set_chats(vec![root.clone(), sub.clone()]);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut sub_failed = sub.clone();
    sub_failed.state = ChatState::Failed {
        message: "sub-agent crashed".to_string(),
    };
    daemon.chats.set_chats(vec![root, sub_failed]);

    let kinds = wait_until(&notifier, 1).await;
    assert_eq!(kinds, vec![NotificationKind::Failed]);
}
