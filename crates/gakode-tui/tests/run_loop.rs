use std::collections::HashSet;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use gakode_contracts::{
    Catalog, ClientFrame, ClientRequest, ClientResponse, ClientResult, Overview, PROTOCOL,
    ServerFrame,
};
use gakode_core::InputEvent;
use gakode_core::{Key, Paths, read_frame, write_frame};
use gakode_tui::{Capture, Client, Cx, Handled, Registry, RenderCx, View, ViewSpec, run_loop};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;
use tokio::net::UnixListener;

struct InertFixture {
    spec: ViewSpec,
}

impl View for InertFixture {
    fn spec(&self) -> ViewSpec {
        self.spec.clone()
    }
    fn title(&self) -> String {
        "inert".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, _ev: &InputEvent, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrderingReply {
    Done,
    SecondError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrderingEvent {
    FrameDrawn(usize),
    ReplyObserved {
        kind: OrderingReply,
        total_replies: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerCommand {
    ReleaseSecond,
    ReleaseFirst,
    Close,
}

#[derive(Default)]
struct OrderingState {
    requested_tags: Vec<u64>,
    response_tags: Vec<u64>,
    response_kinds: Vec<OrderingReply>,
    frames: usize,
    event_tx: Option<tokio::sync::mpsc::UnboundedSender<OrderingEvent>>,
}

struct OrderingFixture {
    state: Arc<Mutex<OrderingState>>,
}

static ORDERING_STATE: OnceLock<Arc<Mutex<OrderingState>>> = OnceLock::new();

fn make_ordering_fixture(_: &Value) -> Box<dyn View> {
    Box::new(OrderingFixture {
        state: ORDERING_STATE
            .get()
            .expect("ordering state initialized")
            .clone(),
    })
}

impl View for OrderingFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "ordering".to_string(),
            arg: Value::Null,
        }
    }

    fn title(&self) -> String {
        "ordering".to_string()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, _cx: &mut Cx) {}

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        if key.code != gakode_core::KeyCode::Char('s') {
            return Handled::No;
        }

        let mut state = self.state.lock().expect("lock ordering state");
        let text = format!("send-{}", state.requested_tags.len());
        state
            .requested_tags
            .push(cx.request(ClientRequest::ChatSend {
                chat: gakode_core::ChatId::from("c-order"),
                input: vec![gakode_contracts::Part::Text { text }],
            }));
        Handled::Yes
    }

    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }

    fn message(&mut self, _value: Value, _cx: &mut Cx) {}

    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

    fn response(&mut self, tag: u64, result: &ClientResult, _cx: &mut Cx) {
        let mut state = self.state.lock().expect("lock ordering state");
        let kind = match result {
            ClientResult::Ok {
                value: ClientResponse::Done,
            } => OrderingReply::Done,
            ClientResult::Err {
                error: gakode_contracts::ServiceError::Failed { message },
            } if message == "second" => OrderingReply::SecondError,
            _ => panic!("unexpected response: {result:?}"),
        };
        state.response_kinds.push(kind);
        state.response_tags.push(tag);
        if let Some(tx) = state.event_tx.as_ref() {
            let _ = tx.send(OrderingEvent::ReplyObserved {
                kind,
                total_replies: state.response_tags.len(),
            });
        }
    }

    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let mut state = self.state.lock().unwrap();
        state.frames += 1;
        if let Some(tx) = state.event_tx.as_ref() {
            let _ = tx.send(OrderingEvent::FrameDrawn(state.frames));
        }
        None
    }
}

fn unique_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("gakode-tui-run-loop-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// IF-13's client side: `run` (here, its inner `run_loop`) must send `WatchOverview` and
/// `Catalog` at start, against a real socket playing the daemon - not only `App` in
/// isolation (round 5, item A).
#[tokio::test]
async fn run_loop_sends_watch_overview_and_catalog_at_start() {
    let dir = unique_dir("bootstrap");
    let socket_path = dir.join("daemon.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind test socket");

    let server = tokio::spawn(async move {
        let (mut stream, _addr) = listener.accept().await.expect("accept");
        let (mut read_half, mut write_half) = stream.split();
        let _hello: Option<ClientFrame> = read_frame(&mut read_half).await.expect("read hello");
        let welcome = ServerFrame::Welcome {
            protocol: PROTOCOL,
            build: "test".to_string(),
            exe: PathBuf::from("/bin/true"),
            pid: 1,
        };
        write_frame(&mut write_half, &welcome)
            .await
            .expect("write welcome");

        let mut saw_watch_overview = false;
        let mut saw_catalog = false;
        while !(saw_watch_overview && saw_catalog) {
            let frame: Option<ClientFrame> =
                read_frame(&mut read_half).await.expect("read request");
            let Some(ClientFrame::Request { id, req }) = frame else {
                break;
            };
            match req {
                ClientRequest::WatchOverview => {
                    saw_watch_overview = true;
                    let resp = ServerFrame::Response {
                        id,
                        result: ClientResult::Ok {
                            value: ClientResponse::Done,
                        },
                    };
                    write_frame(&mut write_half, &resp)
                        .await
                        .expect("respond to WatchOverview");
                }
                ClientRequest::Catalog => {
                    saw_catalog = true;
                    let resp = ServerFrame::Response {
                        id,
                        result: ClientResult::Ok {
                            value: ClientResponse::Catalog {
                                catalog: Catalog::default(),
                            },
                        },
                    };
                    write_frame(&mut write_half, &resp)
                        .await
                        .expect("respond to Catalog");
                }
                _ => {}
            }
        }
        (saw_watch_overview, saw_catalog)
    });

    let paths = Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.clone(),
        runtime_dir: dir.clone(),
    };
    let client = Client::connect(&paths)
        .await
        .expect("handshake should succeed");

    let mut registry = Registry::new();
    registry.view("inert", |_| {
        Box::new(InertFixture {
            spec: ViewSpec {
                kind: "inert".to_string(),
                arg: Value::Null,
            },
        })
    });
    let app = gakode_tui::App::new(
        registry,
        ViewSpec {
            kind: "inert".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("inert view registered");

    let (_input_tx, input_rx) = tokio::sync::mpsc::channel(8);
    let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
    let mut terminal = ratatui::Terminal::new(TestBackend::new(40, 10)).expect("test backend");

    // `App` holds `Box<dyn View>`, which is not `Send`, so `run_loop` cannot be spawned
    // onto another task; race it against the server directly within this task instead.
    let run_fut = run_loop(&mut terminal, client, app, input_rx, resize_rx);
    tokio::pin!(run_fut);
    tokio::select! {
        _ = &mut run_fut => {
            panic!("run_loop exited before the server observed both bootstrap requests");
        }
        result = tokio::time::timeout(Duration::from_secs(5), server) => {
            let (saw_watch_overview, saw_catalog) = result.expect("server should not hang").expect("server task panicked");
            assert!(saw_watch_overview, "run_loop must send ClientRequest::WatchOverview at start");
            assert!(saw_catalog, "run_loop must send ClientRequest::Catalog at start");
        }
    }
}

#[tokio::test]
async fn run_loop_routes_out_of_order_chat_send_replies_once() {
    let state = Arc::new(Mutex::new(OrderingState::default()));
    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<OrderingEvent>();
    state.lock().expect("lock ordering state").event_tx = Some(event_tx);

    let dir = unique_dir("enqueue-ordering");
    let socket_path = dir.join("daemon.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind test socket");
    let (server_cmd_tx, mut server_cmd_rx) =
        tokio::sync::mpsc::unbounded_channel::<ServerCommand>();
    let (chat_ids_tx, chat_ids_rx) = tokio::sync::oneshot::channel::<Vec<u64>>();

    let server = tokio::spawn(async move {
        let (mut stream, _addr) = listener.accept().await.expect("accept");
        let (mut read_half, mut write_half) = stream.split();
        let _hello: Option<ClientFrame> = read_frame(&mut read_half).await.expect("read hello");
        let welcome = ServerFrame::Welcome {
            protocol: PROTOCOL,
            build: "test".to_string(),
            exe: PathBuf::from("/bin/true"),
            pid: 1,
        };
        write_frame(&mut write_half, &welcome)
            .await
            .expect("write welcome");

        let mut saw_watch_overview = false;
        let mut saw_catalog = false;
        let mut saw_focus = false;
        let mut chat_ids = Vec::new();
        while !(saw_watch_overview && saw_catalog && saw_focus && chat_ids.len() == 2) {
            let frame: Option<ClientFrame> =
                read_frame(&mut read_half).await.expect("read request");
            let Some(ClientFrame::Request { id, req }) = frame else {
                panic!("client disconnected before startup and chat requests");
            };
            match req {
                ClientRequest::WatchOverview => {
                    assert!(!saw_watch_overview, "WatchOverview should be sent once");
                    saw_watch_overview = true;
                    write_frame(
                        &mut write_half,
                        &ServerFrame::Response {
                            id,
                            result: ClientResult::Ok {
                                value: ClientResponse::Done,
                            },
                        },
                    )
                    .await
                    .expect("respond to WatchOverview");
                }
                ClientRequest::Catalog => {
                    assert!(!saw_catalog, "Catalog should be sent once");
                    saw_catalog = true;
                    write_frame(
                        &mut write_half,
                        &ServerFrame::Response {
                            id,
                            result: ClientResult::Ok {
                                value: ClientResponse::Catalog {
                                    catalog: Catalog::default(),
                                },
                            },
                        },
                    )
                    .await
                    .expect("respond to Catalog");
                }
                ClientRequest::Focus { .. } => {
                    assert!(!saw_focus, "Focus should be sent once at startup");
                    saw_focus = true;
                    write_frame(
                        &mut write_half,
                        &ServerFrame::Response {
                            id,
                            result: ClientResult::Ok {
                                value: ClientResponse::Done,
                            },
                        },
                    )
                    .await
                    .expect("respond to Focus");
                }
                ClientRequest::ChatSend { chat, input } => {
                    assert_eq!(chat.as_str(), "c-order");
                    let [gakode_contracts::Part::Text { text }] = input.as_slice() else {
                        panic!("expected one text part");
                    };
                    assert_eq!(text, &format!("send-{}", chat_ids.len()));
                    chat_ids.push(id);
                }
                other => panic!("unexpected request while routing replies: {other:?}"),
            }
        }

        assert_eq!(chat_ids.len(), 2, "expected exactly two ChatSend requests");
        assert_ne!(chat_ids[0], chat_ids[1], "ChatSend tags must differ");
        chat_ids_tx
            .send(chat_ids.clone())
            .expect("report observed ChatSend ids");

        let Some(ServerCommand::ReleaseSecond) = server_cmd_rx.recv().await else {
            panic!("missing command to release second ChatSend reply");
        };
        write_frame(
            &mut write_half,
            &ServerFrame::Response {
                id: chat_ids[1],
                result: ClientResult::Err {
                    error: gakode_contracts::ServiceError::Failed {
                        message: "second".into(),
                    },
                },
            },
        )
        .await
        .expect("respond to second ChatSend first");

        let Some(ServerCommand::ReleaseFirst) = server_cmd_rx.recv().await else {
            panic!("missing command to release first ChatSend reply");
        };
        write_frame(
            &mut write_half,
            &ServerFrame::Response {
                id: chat_ids[0],
                result: ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            },
        )
        .await
        .expect("respond to first ChatSend second");

        let Some(ServerCommand::Close) = server_cmd_rx.recv().await else {
            panic!("missing command to close server after final draw");
        };

        tokio::io::AsyncWriteExt::shutdown(&mut write_half)
            .await
            .expect("shut down daemon write half");
        let trailing: Option<ClientFrame> = read_frame(&mut read_half)
            .await
            .expect("read client EOF after daemon half-close");
        assert!(
            trailing.is_none(),
            "expected client EOF, got trailing frame: {trailing:?}"
        );

        chat_ids
    });

    let paths = Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.clone(),
        runtime_dir: dir.clone(),
    };

    let chat_ids = tokio::time::timeout(Duration::from_secs(5), async {
        let client = Client::connect(&paths)
            .await
            .expect("handshake should succeed");

        assert!(
            ORDERING_STATE.set(state.clone()).is_ok(),
            "ordering state should only be set once"
        );
        let mut registry = Registry::new();
        registry.view("ordering", make_ordering_fixture);
        let app = gakode_tui::App::new(
            registry,
            ViewSpec {
                kind: "ordering".to_string(),
                arg: Value::Null,
            },
            40,
            10,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("ordering view registered");

        let (input_tx, input_rx) = tokio::sync::mpsc::channel(8);
        let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
        let mut terminal =
            ratatui::Terminal::new(TestBackend::new(40, 10)).expect("test backend");

        let run_fut = run_loop(&mut terminal, client, app, input_rx, resize_rx);
        tokio::pin!(run_fut);

        let mut latest_frame = 0usize;
        while latest_frame < 3 {
            tokio::select! {
                run = &mut run_fut => {
                    panic!("run_loop exited before startup draws completed: {run:?}");
                }
                event = event_rx.recv() => {
                    let Some(event) = event else {
                        panic!("ordering event stream closed before startup draws");
                    };
                    if let OrderingEvent::FrameDrawn(frame) = event {
                        latest_frame = frame;
                    }
                }
            }
        }

        input_tx
            .send(InputEvent::Key {
                key: Key::from_str("s").unwrap(),
            })
            .await
            .expect("queue first send key after startup draws");
        input_tx
            .send(InputEvent::Key {
                key: Key::from_str("s").unwrap(),
            })
            .await
            .expect("queue second send key after startup draws");

        let chat_ids = tokio::select! {
            run = &mut run_fut => {
                panic!("run_loop exited before daemon observed both ChatSend requests: {run:?}");
            }
            ids = chat_ids_rx => {
                ids.expect("server should report observed ChatSend ids")
            }
        };

        server_cmd_tx
            .send(ServerCommand::ReleaseSecond)
            .expect("release second ChatSend reply first");

        let mut second_reply_seen_at = None;
        while second_reply_seen_at.is_none()
            || latest_frame
                <= second_reply_seen_at.expect("second-reply frame snapshot should exist")
        {
            tokio::select! {
                run = &mut run_fut => {
                    panic!("run_loop exited before second reply draw was observed: {run:?}");
                }
                event = event_rx.recv() => {
                    let Some(event) = event else {
                        panic!("ordering event stream closed before second reply draw");
                    };
                    match event {
                        OrderingEvent::FrameDrawn(frame) => {
                            latest_frame = frame;
                        }
                        OrderingEvent::ReplyObserved { kind, total_replies } => {
                            assert_eq!(total_replies, 1, "first observed reply should be the reversed second tag");
                            assert_eq!(kind, OrderingReply::SecondError, "second ChatSend must surface its error before the first reply is released");
                            second_reply_seen_at = Some(latest_frame);
                        }
                    }
                }
            }
        }

        server_cmd_tx
            .send(ServerCommand::ReleaseFirst)
            .expect("release first ChatSend reply second");

        let mut first_reply_seen_at = None;
        while first_reply_seen_at.is_none()
            || latest_frame <= first_reply_seen_at.expect("first-reply frame snapshot should exist")
        {
            tokio::select! {
                run = &mut run_fut => {
                    panic!("run_loop exited before final reply draw was observed: {run:?}");
                }
                event = event_rx.recv() => {
                    let Some(event) = event else {
                        panic!("ordering event stream closed before final reply draw");
                    };
                    match event {
                        OrderingEvent::FrameDrawn(frame) => {
                            latest_frame = frame;
                        }
                        OrderingEvent::ReplyObserved { kind, total_replies } => {
                            assert_eq!(total_replies, 2, "exactly two ChatSend replies should be observed");
                            assert_eq!(kind, OrderingReply::Done, "first ChatSend must finish with Done after second error draw");
                            first_reply_seen_at = Some(latest_frame);
                        }
                    }
                }
            }
        }

        server_cmd_tx
            .send(ServerCommand::Close)
            .expect("close server only after final reply draw");

        let run_result = run_fut.await.expect("run_loop should not fail");
        assert_eq!(run_result, gakode_tui::Exit::Disconnected);
        drop(input_tx);

        let server_chat_ids = server.await.expect("server task panicked");
        assert_eq!(
            server_chat_ids, chat_ids,
            "server should return the same observed ChatSend ids"
        );
        chat_ids
    })
    .await
    .expect("connect/handshake/orchestration/server should complete before harness deadline");

    let state = state.lock().expect("lock final ordering state");
    assert_eq!(
        state.frames, 7,
        "initial draw, Catalog draw, Focus draw, two input draws, and two ChatSend reply draws"
    );
    assert_eq!(state.requested_tags.len(), 2, "expected two sends");
    assert_eq!(state.response_tags.len(), 2, "expected two replies");
    assert_eq!(
        chat_ids.len(),
        2,
        "daemon should observe exactly two ChatSend requests"
    );
    assert_eq!(
        state.response_tags,
        vec![state.requested_tags[1], state.requested_tags[0]],
        "responses should be routed once each in reverse order"
    );
    assert_eq!(
        state.response_kinds,
        vec![OrderingReply::SecondError, OrderingReply::Done],
        "reversed replies should preserve mixed error/done semantics"
    );
    assert_eq!(
        state
            .response_tags
            .iter()
            .copied()
            .collect::<HashSet<_>>()
            .len(),
        2,
        "response tags must not contain duplicates"
    );
}

/// `Push::Overview` must update what `Cx::overview`/`RenderCx.overview`/`cx.project()`
/// see, and reach every view - exercised through `App` directly, deterministically.
#[test]
fn push_overview_updates_cx_overview_rendercx_and_project() {
    use gakode_contracts::{ChatState, ChatSummary, ProjectState, ProjectSummary, Push};
    use gakode_core::{ChatId, KeyCode, ProjectId};

    struct ObservingFixture {
        chat_id: ChatId,
        last_project_count: Option<usize>,
        last_cx_project: Option<String>,
    }
    impl View for ObservingFixture {
        // The view's own `spec()` (not the factory key it is registered under) is what
        // `App` uses to resolve `cx.project()`, per `pane_project`.
        fn spec(&self) -> ViewSpec {
            ViewSpec::chat(&self.chat_id)
        }
        fn title(&self) -> String {
            "observing".to_string()
        }
        fn capture(&self) -> Capture {
            Capture::Normal
        }
        fn open(&mut self, _cx: &mut Cx) {}
        fn close(&mut self, _cx: &mut Cx) {}
        fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
            let InputEvent::Key { key } = ev else {
                return Handled::No;
            };
            if key.code == KeyCode::Char('o') {
                self.last_project_count = Some(cx.overview().projects.len());
                self.last_cx_project = cx.project().map(|p| p.as_str().to_string());
                Handled::Yes
            } else {
                Handled::No
            }
        }
        fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
            Handled::No
        }
        fn message(&mut self, _value: Value, _cx: &mut Cx) {}
        fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}
        fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
        fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
            let text = format!(
                "rendercx-projects={} cx-project={}",
                cx.overview.projects.len(),
                self.last_cx_project
                    .clone()
                    .unwrap_or_else(|| "none".to_string())
            );
            buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
            let _ = self.last_project_count;
            None
        }
    }

    let chat_id = ChatId::from("c-observed");
    let project_id = ProjectId::from("p-observed");

    fn make_observing(arg: &Value) -> Box<dyn View> {
        let chat_id = arg
            .get("chat")
            .and_then(|v| v.as_str())
            .map(ChatId::from)
            .unwrap_or_default();
        Box::new(ObservingFixture {
            chat_id,
            last_project_count: None,
            last_cx_project: None,
        })
    }

    let mut registry = Registry::new();
    registry.view("observing", make_observing);
    let mut app = gakode_tui::App::new(
        registry,
        ViewSpec {
            kind: "observing".to_string(),
            arg: serde_json::json!({ "chat": chat_id.as_str() }),
        },
        80,
        10,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("observing view registered");

    let overview = Overview {
        projects: vec![ProjectSummary {
            id: project_id.clone(),
            root: PathBuf::from("/tmp/project"),
            name: "project".to_string(),
            state: ProjectState::Ready,
            jailed: true,
            profile: "private".to_string(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![ChatSummary {
            id: chat_id.clone(),
            project: project_id.clone(),
            parent: None,
            agent: "lead".to_string(),
            profile: "private".to_string(),
            model: gakode_core::config::ModelRef::from_str("anthropic/claude").unwrap(),
            variant: None,
            title: "t".to_string(),
            state: ChatState::Idle,
            step: None,
            tasks_done: 0,
            tasks_total: 0,
            usage: Default::default(),
            context_percent: None,
            context_tokens: None,
            context_limit: None,
            cost_usd: None,
            cost_estimated: false,
            auto_edit: false,
            allow_all: false,
            queued: 0,
            turn_started: None,
            worked_ms: 0,
            last_worked_ms: None,
            updated: 0,
        }],
        attention: vec![],
        terminals: vec![],
    };
    app.push(Push::Overview { overview });

    app.handle_input(InputEvent::Key {
        key: Key::from_str("o").unwrap(),
    });

    let screen = app.screen(80, 10).join("\n");
    assert!(
        screen.contains("rendercx-projects=1"),
        "RenderCx.overview should see the pushed Overview:\n{screen}"
    );
    assert!(
        screen.contains(&format!("cx-project={}", project_id.as_str())),
        "cx.project() should resolve the chat's project from the pushed Overview:\n{screen}"
    );
}

#[tokio::test]
async fn run_loop_sends_focus_requests_on_outer_focus_changes() {
    use gakode_core::ChatId;

    let dir = unique_dir("focus");
    let socket_path = dir.join("daemon.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind test socket");

    let focused_chat = ChatId::from("c-focused");
    let focused_chat_for_server = focused_chat.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _addr) = listener.accept().await.expect("accept");
        let (mut read_half, mut write_half) = stream.split();
        let _hello: Option<ClientFrame> = read_frame(&mut read_half).await.expect("read hello");
        let welcome = ServerFrame::Welcome {
            protocol: PROTOCOL,
            build: "test".to_string(),
            exe: PathBuf::from("/bin/true"),
            pid: 1,
        };
        write_frame(&mut write_half, &welcome)
            .await
            .expect("write welcome");

        let mut saw_focus_lost = false;
        while !saw_focus_lost {
            let frame: Option<ClientFrame> =
                read_frame(&mut read_half).await.expect("read request");
            let Some(ClientFrame::Request { id, req }) = frame else {
                break;
            };
            let result = match req {
                ClientRequest::Catalog => ClientResult::Ok {
                    value: ClientResponse::Catalog {
                        catalog: Catalog::default(),
                    },
                },
                ClientRequest::Focus {
                    chat: Some(chat),
                    active,
                } if chat == focused_chat_for_server && !active => {
                    saw_focus_lost = true;
                    ClientResult::Ok {
                        value: ClientResponse::Done,
                    }
                }
                _ => ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            };
            let resp = ServerFrame::Response { id, result };
            write_frame(&mut write_half, &resp)
                .await
                .expect("write response");
        }
        saw_focus_lost
    });

    let paths = Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.clone(),
        runtime_dir: dir.clone(),
    };
    let client = Client::connect(&paths)
        .await
        .expect("handshake should succeed");

    let mut registry = Registry::new();
    registry.view("inert", |arg| {
        let chat = arg
            .get("chat")
            .and_then(Value::as_str)
            .map(ChatId::from)
            .unwrap_or_default();
        Box::new(InertFixture {
            spec: ViewSpec::chat(&chat),
        })
    });
    let app = gakode_tui::App::new(
        registry,
        ViewSpec {
            kind: "inert".to_string(),
            arg: serde_json::json!({"chat": focused_chat.as_str()}),
        },
        40,
        10,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("inert view registered");

    let (input_tx, input_rx) = tokio::sync::mpsc::channel(8);
    let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
    let mut terminal = ratatui::Terminal::new(TestBackend::new(40, 10)).expect("test backend");

    input_tx
        .send(InputEvent::Focus { gained: false })
        .await
        .expect("queue focus lost event");

    let run_result = tokio::time::timeout(
        Duration::from_secs(5),
        run_loop(&mut terminal, client, app, input_rx, resize_rx),
    )
    .await
    .expect("run_loop should exit after the daemon side closes");
    assert!(
        run_result.is_ok(),
        "run_loop should not fail: {run_result:?}"
    );

    assert_eq!(run_result.unwrap(), gakode_tui::Exit::Disconnected);
    let saw_focus_lost = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server should not hang")
        .expect("server task panicked");
    assert!(
        saw_focus_lost,
        "run_loop must send ClientRequest::Focus with active=false on outer focus loss"
    );
}
