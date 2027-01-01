mod common;

use async_trait::async_trait;
use common::*;
use gakode_contracts::testing::{FakeChats, chat_summary, project_summary};
use gakode_contracts::{
    ChatChange, ChatPush, ChatSnapshot, ChatState, ChatSummary, Chats, ClientRequest,
    ClientResponse, ClientResult, Decision, LiveEvent, LogRecord, NewChat, Overview, Part,
    ProjectState, Push, ServerFrame, ServiceError, SpawnAgent, SubagentReport, TaskBoard, ToolCtx,
};
use gakode_core::{AttentionId, ChatId};
use gakode_daemon::{Notification, Notifier};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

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

#[tokio::test]
async fn watching_the_overview_twice_leaves_exactly_one_live_stream() {
    let daemon = spawn_daemon("watch-overview-twice", Arc::new(NoopNotifier)).await;
    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, gakode_contracts::PROTOCOL).await;

    let first = request(&mut stream, 1, ClientRequest::WatchOverview).await;
    assert!(matches!(
        first,
        ServerFrame::Response {
            result: ClientResult::Ok {
                value: ClientResponse::Done
            },
            ..
        }
    ));
    read_overview_push(&mut stream).await; // the first watch's initial push

    let second = request(&mut stream, 2, ClientRequest::WatchOverview).await;
    assert!(matches!(
        second,
        ServerFrame::Response {
            result: ClientResult::Ok {
                value: ClientResponse::Done
            },
            ..
        }
    ));
    read_overview_push(&mut stream).await; // the second watch's initial push

    // Drain any further initial pushes from a possibly-not-yet-aborted first
    // stream, then make exactly one state change and confirm exactly one
    // overview push follows (not two, which would mean both streams survived).
    daemon
        .projects
        .set_projects(vec![project_summary("only-one", ProjectState::Ready)]);
    let mut seen = 0;
    loop {
        let overview =
            tokio::time::timeout(Duration::from_millis(500), read_overview_push(&mut stream)).await;
        match overview {
            Ok(ov) if ov.projects.len() == 1 && ov.projects[0].name == "only-one" => {
                seen += 1;
                break;
            }
            Ok(_) => continue, // a leftover push from before the change; keep draining
            Err(_) => break,
        }
    }
    assert_eq!(
        seen, 1,
        "exactly one overview-push stream should remain live after watching twice"
    );

    // No second, duplicate push for the same change should follow.
    let duplicate =
        tokio::time::timeout(Duration::from_millis(300), read_overview_push(&mut stream)).await;
    assert!(
        duplicate.is_err(),
        "a second watch must not leave two live overview-push streams"
    );
}

/// Delegates every `Chats` method to a real `FakeChats`, except `subscribe`,
/// which answers `NotFound` for one specific chat id - simulating a chat that
/// was deleted after a client asked to watch it.
struct ChatsWithoutOne {
    inner: Arc<FakeChats>,
    missing: ChatId,
}

#[async_trait]
impl Chats for ChatsWithoutOne {
    fn watch(&self) -> watch::Receiver<Vec<ChatSummary>> {
        self.inner.watch()
    }
    async fn create(&self, new: NewChat) -> Result<ChatId, ServiceError> {
        self.inner.create(new).await
    }
    async fn send(&self, chat: &ChatId, input: Vec<Part>) -> Result<(), ServiceError> {
        self.inner.send(chat, input).await
    }
    async fn cancel(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.inner.cancel(chat).await
    }
    async fn update(&self, chat: &ChatId, change: ChatChange) -> Result<(), ServiceError> {
        self.inner.update(chat, change).await
    }
    async fn compact(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.inner.compact(chat).await
    }
    async fn request_compaction(&self, chat: &ChatId, summary: String) -> Result<(), ServiceError> {
        self.inner.request_compaction(chat, summary).await
    }
    async fn delete(&self, chat: &ChatId) -> Result<(), ServiceError> {
        self.inner.delete(chat).await
    }
    async fn subscribe(
        &self,
        chat: &ChatId,
        limit: usize,
    ) -> Result<(ChatSnapshot, broadcast::Receiver<ChatPush>), ServiceError> {
        if chat == &self.missing {
            return Err(ServiceError::NotFound);
        }
        self.inner.subscribe(chat, limit).await
    }
    async fn history(
        &self,
        chat: &ChatId,
        before: u64,
        limit: usize,
    ) -> Result<Vec<LogRecord>, ServiceError> {
        self.inner.history(chat, before, limit).await
    }
    async fn run_subagent(
        &self,
        parent: &ToolCtx,
        spawn: SpawnAgent,
        cancel: CancellationToken,
    ) -> Result<SubagentReport, ServiceError> {
        self.inner.run_subagent(parent, spawn, cancel).await
    }
    async fn set_tasks(&self, chat: &ChatId, board: TaskBoard) -> Result<(), ServiceError> {
        self.inner.set_tasks(chat, board).await
    }
    async fn tasks(&self, chat: &ChatId) -> Result<TaskBoard, ServiceError> {
        self.inner.tasks(chat).await
    }
    fn auto_edit(&self, root_chat: &ChatId) -> bool {
        self.inner.auto_edit(root_chat)
    }

    fn allow_all(&self, root_chat: &ChatId) -> bool {
        self.inner.allow_all(root_chat)
    }
    fn notice(&self, chat: &ChatId, text: String) {
        self.inner.notice(chat, text)
    }
    fn attention_resolved(
        &self,
        chat: &ChatId,
        id: AttentionId,
        tool: Option<String>,
        decision: Decision,
    ) {
        self.inner.attention_resolved(chat, id, tool, decision)
    }
    fn publish(&self, chat: &ChatId, event: LiveEvent) {
        self.inner.publish(chat, event)
    }
    async fn shutdown(&self) {
        self.inner.shutdown().await
    }
}

#[tokio::test]
async fn chat_watch_of_a_deleted_chat_answers_an_error_not_done() {
    let inner = FakeChats::new();
    inner.set_chats(vec![chat_summary("c-live", ChatState::Idle)]);
    let chats: Arc<dyn Chats> = Arc::new(ChatsWithoutOne {
        inner,
        missing: ChatId::from("c-deleted"),
    });
    let daemon = spawn_daemon_with(
        "chat-watch-deleted",
        Arc::new(NoopNotifier),
        None,
        Some(chats),
    )
    .await;

    let mut stream = connect(&daemon.paths).await;
    hello(&mut stream, gakode_contracts::PROTOCOL).await;

    let resp = request(
        &mut stream,
        1,
        ClientRequest::ChatWatch {
            chat: ChatId::from("c-deleted"),
        },
    )
    .await;
    match resp {
        ServerFrame::Response {
            result: ClientResult::Err {
                error: ServiceError::NotFound,
            },
            ..
        } => {}
        other => panic!("expected an error Response for a deleted chat, got {other:?}"),
    }

    // A live chat must still work normally on the same connection.
    let resp = request(
        &mut stream,
        2,
        ClientRequest::ChatWatch {
            chat: ChatId::from("c-live"),
        },
    )
    .await;
    assert!(matches!(
        resp,
        ServerFrame::Response {
            result: ClientResult::Ok {
                value: ClientResponse::Done
            },
            ..
        }
    ));
}
