mod common;

use common::*;
use gakode_contracts::testing::{chat_summary, project_summary};
use gakode_contracts::{
    ChatState, ClientRequest, Overview, PROTOCOL, ProjectState, Push, ServerFrame,
};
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

async fn read_latest(stream: &mut UnixStream) -> Overview {
    let mut last = None;
    while let Ok(ov) =
        tokio::time::timeout(Duration::from_millis(300), read_overview_push(stream)).await
    {
        last = Some(ov);
    }
    last.expect("expected at least one overview push")
}

#[tokio::test]
async fn updates_from_several_sources_are_merged_into_one_overview() {
    let daemon = spawn_daemon("overview-merge", Arc::new(NoopNotifier)).await;
    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, PROTOCOL).await;
    request(&mut stream, 1, ClientRequest::WatchOverview).await;
    let _initial = read_overview_push(&mut stream).await;

    daemon
        .projects
        .set_projects(vec![project_summary("proj-a", ProjectState::Ready)]);
    daemon
        .chats
        .set_chats(vec![chat_summary("c-1", ChatState::Idle)]);

    let merged = read_latest(&mut stream).await;
    assert_eq!(merged.projects.len(), 1);
    assert_eq!(merged.chats.len(), 1);
    assert_eq!(merged.projects[0].name, "proj-a");
    assert_eq!(merged.chats[0].id.as_str(), "c-1");
}
