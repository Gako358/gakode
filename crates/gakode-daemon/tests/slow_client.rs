mod common;

use common::*;
use gakode_contracts::testing::{chat_summary, project_summary};
use gakode_contracts::{
    ChatPush, ChatState, ClientRequest, LiveEvent, Overview, PROTOCOL, ProjectState, Push,
    ServerFrame, TermKind, TermOpen,
};
use gakode_core::ChatId;
use gakode_daemon::{Notification, Notifier};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;

struct NoopNotifier;
impl Notifier for NoopNotifier {
    fn notify(&self, _note: Notification) {}
}

async fn read_overview_push(stream: &mut UnixStream) -> Overview {
    loop {
        let frame = gakode_core::read_frame::<ServerFrame, _>(stream)
            .await
            .unwrap()
            .unwrap();
        if let ServerFrame::Push {
            push: Push::Overview { overview },
        } = frame
        {
            return overview;
        }
    }
}

async fn read_chat_live_text(stream: &mut UnixStream) -> String {
    loop {
        let frame = gakode_core::read_frame::<ServerFrame, _>(stream)
            .await
            .unwrap()
            .unwrap();
        if let ServerFrame::Push {
            push:
                Push::Chat {
                    item:
                        ChatPush::Live {
                            event: LiveEvent::TextDelta { text },
                        },
                    ..
                },
        } = frame
        {
            return text;
        }
    }
}

async fn read_term_frame(stream: &mut UnixStream) {
    loop {
        let frame = gakode_core::read_frame::<ServerFrame, _>(stream)
            .await
            .unwrap()
            .unwrap();
        if let ServerFrame::Push {
            push: Push::Term { .. },
        } = frame
        {
            return;
        }
    }
}

#[tokio::test]
async fn a_client_that_stops_reading_does_not_delay_another() {
    let daemon = spawn_daemon("slow-client", Arc::new(NoopNotifier)).await;

    let mut slow = connect(&daemon.paths).await;
    hello(&mut slow, PROTOCOL).await;
    request(&mut slow, 1, ClientRequest::WatchOverview).await;
    read_overview_push(&mut slow).await; // drain the initial push, then never read again

    let mut fast = connect(&daemon.paths).await;
    hello(&mut fast, PROTOCOL).await;
    request(&mut fast, 1, ClientRequest::WatchOverview).await;
    read_overview_push(&mut fast).await;

    for i in 0..5 {
        daemon.projects.set_projects(vec![project_summary(
            &format!("proj-{i}"),
            ProjectState::Ready,
        )]);
        let overview = tokio::time::timeout(Duration::from_secs(2), read_overview_push(&mut fast))
            .await
            .expect("the fast client must not be delayed by the stalled one");
        assert_eq!(overview.projects.len(), 1);
    }

    drop(slow);
}

#[tokio::test]
async fn a_client_that_stops_reading_does_not_delay_another_chats_push() {
    let daemon = spawn_daemon("slow-client-chat", Arc::new(NoopNotifier)).await;
    daemon.chats.set_chats(vec![
        chat_summary("c-slow", ChatState::Idle),
        chat_summary("c-fast", ChatState::Idle),
    ]);

    let mut slow = connect(&daemon.paths).await;
    hello(&mut slow, PROTOCOL).await;
    request(
        &mut slow,
        1,
        ClientRequest::ChatWatch {
            chat: ChatId::from("c-slow"),
        },
    )
    .await;
    // drain the initial Reset, then never read again

    let mut fast = connect(&daemon.paths).await;
    hello(&mut fast, PROTOCOL).await;
    request(
        &mut fast,
        1,
        ClientRequest::ChatWatch {
            chat: ChatId::from("c-fast"),
        },
    )
    .await;

    for i in 0..5 {
        daemon.chats.push(
            &ChatId::from("c-fast"),
            ChatPush::Live {
                event: LiveEvent::TextDelta {
                    text: format!("t{i}"),
                },
            },
        );
        let text = tokio::time::timeout(Duration::from_secs(2), read_chat_live_text(&mut fast))
            .await
            .expect("the fast client's chat push must not be delayed by the stalled one");
        assert_eq!(text, format!("t{i}"));
    }

    drop(slow);
}

#[tokio::test]
async fn a_client_that_stops_reading_does_not_delay_another_terminal_push() {
    let daemon = spawn_daemon("slow-client-term", Arc::new(NoopNotifier)).await;

    let mut slow = connect(&daemon.paths).await;
    hello(&mut slow, PROTOCOL).await;
    let open = TermOpen {
        project: None,
        cwd: "/tmp".into(),
        kind: TermKind::Shell,
        title: None,
        cols: 80,
        rows: 24,
    };
    request(&mut slow, 1, ClientRequest::TermOpen { open: open.clone() }).await;
    let slow_term =
        match request(&mut slow, 2, ClientRequest::TermOpen { open: open.clone() }).await {
            ServerFrame::Response {
                result:
                    gakode_contracts::ClientResult::Ok {
                        value: gakode_contracts::ClientResponse::Term { id },
                    },
                ..
            } => id,
            other => panic!("expected a Term response, got {other:?}"),
        };
    request(
        &mut slow,
        3,
        ClientRequest::TermWatch {
            term: slow_term,
            cols: 80,
            rows: 24,
        },
    )
    .await;
    // drain the initial full frame, then never read again

    let mut fast = connect(&daemon.paths).await;
    hello(&mut fast, PROTOCOL).await;
    let fast_term = match request(&mut fast, 1, ClientRequest::TermOpen { open }).await {
        ServerFrame::Response {
            result:
                gakode_contracts::ClientResult::Ok {
                    value: gakode_contracts::ClientResponse::Term { id },
                },
            ..
        } => id,
        other => panic!("expected a Term response, got {other:?}"),
    };
    request(
        &mut fast,
        2,
        ClientRequest::TermWatch {
            term: fast_term.clone(),
            cols: 80,
            rows: 24,
        },
    )
    .await;
    read_term_frame(&mut fast).await; // the initial full frame

    for _ in 0..5 {
        daemon.terminals.set_frame(gakode_contracts::TermFrame {
            rev: 0,
            full: true,
            cols: 80,
            rows: 24,
            changed: vec![],
            cursor: None,
            mouse: false,
            title: String::new(),
            scrollback: 0,
        });
        tokio::time::timeout(Duration::from_secs(2), read_term_frame(&mut fast))
            .await
            .expect("the fast client's terminal push must not be delayed by the stalled one");
    }

    drop(slow);
}
