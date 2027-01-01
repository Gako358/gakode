mod common;

use common::*;
use gakode_contracts::testing::{ChatsCall, chat_summary};
use gakode_contracts::{
    ChatState, ClientRequest, ClientResult, ServerFrame, TermKind, TermSummary,
};
use gakode_core::{ProjectId, TermId};
use std::path::Path;
use std::sync::Arc;

struct NoopNotifier;

impl gakode_daemon::Notifier for NoopNotifier {
    fn notify(&self, _note: gakode_daemon::Notification) {}
}

#[tokio::test]
async fn project_close_cancels_and_closes_only_the_target_project() {
    let daemon = spawn_daemon("close-project", Arc::new(NoopNotifier)).await;

    let project_a = ProjectId::from_root(Path::new("/tmp/gakode-close-a"));
    let project_b = ProjectId::from_root(Path::new("/tmp/gakode-close-b"));

    let mut chat_a = chat_summary("c-a", ChatState::Thinking);
    chat_a.project = project_a.clone();
    let mut sub_a = chat_summary("c-a-sub", ChatState::Thinking);
    sub_a.project = project_a.clone();
    sub_a.parent = Some(chat_a.id.clone());
    let mut chat_b = chat_summary("c-b", ChatState::Thinking);
    chat_b.project = project_b.clone();
    daemon
        .chats
        .set_chats(vec![chat_a.clone(), sub_a.clone(), chat_b.clone()]);

    let term_a = TermSummary {
        id: TermId::from("t-a"),
        project: Some(project_a.clone()),
        title: "a".to_string(),
        kind: TermKind::Shell,
        exited: None,
    };
    let term_b = TermSummary {
        id: TermId::from("t-b"),
        project: Some(project_b.clone()),
        title: "b".to_string(),
        kind: TermKind::Shell,
        exited: None,
    };
    let term_none = TermSummary {
        id: TermId::from("t-none"),
        project: None,
        title: "none".to_string(),
        kind: TermKind::Shell,
        exited: None,
    };
    daemon
        .terminals
        .set_list(vec![term_a.clone(), term_b.clone(), term_none.clone()]);

    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, gakode_contracts::PROTOCOL).await;
    let resp = request(
        &mut stream,
        1,
        ClientRequest::ProjectClose {
            project: project_a.clone(),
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

    let calls = daemon.chats.calls();
    assert!(calls.contains(&ChatsCall::Cancel(chat_a.id.clone())));
    assert!(
        calls.contains(&ChatsCall::Cancel(sub_a.id.clone())),
        "sub-agents of the closed project must also be cancelled"
    );
    assert!(!calls.contains(&ChatsCall::Cancel(chat_b.id.clone())));

    assert_eq!(
        daemon.terminals.closed(),
        vec![term_a.id.clone()],
        "only the target project's terminal must be closed"
    );

    assert_eq!(daemon.projects.closed(), vec![project_a]);
}
