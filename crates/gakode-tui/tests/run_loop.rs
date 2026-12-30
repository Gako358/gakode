use std::path::PathBuf;
use std::str::FromStr;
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
            cost_usd: None,
            cost_estimated: false,
            auto_edit: false,
            queued: 0,
            turn_started: None,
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

    let saw_focus_lost = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server should not hang")
        .expect("server task panicked");
    assert!(
        saw_focus_lost,
        "run_loop must send ClientRequest::Focus with active=false on outer focus loss"
    );
}
