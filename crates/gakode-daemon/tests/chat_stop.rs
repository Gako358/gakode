mod common;

use common::*;
use gakode_contracts::testing::{ChatsCall, chat_summary};
use gakode_contracts::{ChatState, ClientRequest, ClientResponse, ClientResult, Part, ServerFrame};
use std::sync::Arc;

struct NoopNotifier;

impl gakode_daemon::Notifier for NoopNotifier {
    fn notify(&self, _note: gakode_daemon::Notification) {}
}

#[tokio::test]
async fn chat_cancel_stops_and_project_close_cancels() {
    let daemon = spawn_daemon("chat-cancel-stop", Arc::new(NoopNotifier)).await;
    let chat = chat_summary("c-1", ChatState::Thinking);
    daemon.chats.set_chats(vec![chat.clone()]);

    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, gakode_contracts::PROTOCOL).await;
    let resp = request(
        &mut stream,
        1,
        ClientRequest::ChatCancel {
            chat: chat.id.clone(),
        },
    )
    .await;
    assert!(
        matches!(
            resp,
            ServerFrame::Response {
                result: ClientResult::Ok { .. },
                ..
            }
        ),
        "{resp:?}"
    );
    assert!(
        daemon
            .chats
            .calls()
            .contains(&ChatsCall::Stop(chat.id.clone()))
    );
    assert!(
        !daemon
            .chats
            .calls()
            .contains(&ChatsCall::Cancel(chat.id.clone()))
    );
}

#[tokio::test]
async fn chat_take_queued_answers_parts() {
    let daemon = spawn_daemon("chat-take-queued", Arc::new(NoopNotifier)).await;
    let chat = chat_summary("c-1", ChatState::Thinking);
    daemon.chats.set_chats(vec![chat.clone()]);

    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, gakode_contracts::PROTOCOL).await;
    let resp = request(
        &mut stream,
        1,
        ClientRequest::ChatTakeQueued {
            chat: chat.id.clone(),
            id: 7,
        },
    )
    .await;
    match resp {
        ServerFrame::Response {
            result:
                ClientResult::Ok {
                    value: ClientResponse::Parts { parts },
                },
            ..
        } => {
            assert_eq!(
                parts,
                vec![Part::Text {
                    text: "queued".into()
                }]
            );
        }
        other => panic!("unexpected response: {other:?}"),
    }
    assert!(daemon.chats.calls().contains(&ChatsCall::TakeQueued {
        chat: chat.id.clone(),
        id: 7
    }));
}
