use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gakode_contracts::{
    Catalog, ChatPush, ChatSnapshot, ChatState, ChatSummary, ClientFrame, ClientRequest,
    ClientResponse, ClientResult, LiveEvent, PROTOCOL, Push, ServerFrame, Usage,
};
use gakode_core::{ChatId, Key, Paths, ProjectId};
use gakode_tui::{App, Client, Registry, ViewSpec, run_loop};
use ratatui::backend::{Backend, ClearType, TestBackend};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use tokio::net::UnixListener;

use crate::harness::{Measurement, draws, ns};

const DELTAS: usize = 300;

/// Wraps any `Backend` (here `TestBackend`) and counts every call to `draw`, so a burst of
/// queued pushes can be measured by how many terminal draws it actually took (AC4) as well
/// as by how long it took.
struct CountingBackend<B> {
    inner: B,
    draws: Arc<AtomicU64>,
}

impl<B> CountingBackend<B> {
    fn new(inner: B, draws: Arc<AtomicU64>) -> Self {
        Self { inner, draws }
    }
}

impl<B: Backend> Backend for CountingBackend<B> {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.draws.fetch_add(1, Ordering::SeqCst);
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<ratatui::backend::WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn unique_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gakode-bench-chat-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn sample_summary(chat: ChatId, project: ProjectId) -> ChatSummary {
    ChatSummary {
        id: chat,
        project,
        parent: None,
        agent: "lead".to_string(),
        profile: "private".to_string(),
        model: gakode_core::config::ModelRef::from_str("bench/bench-model").unwrap(),
        variant: None,
        title: "bench chat".to_string(),
        state: ChatState::Responding,
        step: None,
        tasks_done: 0,
        tasks_total: 0,
        usage: Usage::default(),
        context_percent: None,
        cost_usd: None,
        cost_estimated: false,
        auto_edit: false,
        allow_all: false,
        queued: 0,
        turn_started: None,
        worked_ms: 0,
        last_worked_ms: None,
        updated: 0,
    }
}

/// Drives a real `run_loop`/`Client::connect` against a fake daemon on a Unix socket, with
/// `gakode_chatview::register`ed chat view, streaming `deltas` `ChatPush::Live` text deltas
/// (the streaming path this plan speeds up) and counting how many terminal draws the client
/// actually performed.
async fn run_burst(deltas: usize) -> (u64, u64) {
    let dir = unique_dir();
    let socket_path = dir.join("daemon.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind bench socket");

    let chat = ChatId::new();
    let project = ProjectId::from_root(&dir);
    let summary = sample_summary(chat.clone(), project);

    let start = Instant::now();

    let server_chat = chat.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _addr) = listener.accept().await.expect("accept");
        let (mut read_half, mut write_half) = stream.split();
        let _hello: Option<ClientFrame> = gakode_core::read_frame(&mut read_half)
            .await
            .unwrap_or(None);
        let welcome = ServerFrame::Welcome {
            protocol: PROTOCOL,
            build: "bench".to_string(),
            exe: PathBuf::from("/bin/true"),
            pid: 1,
        };
        gakode_core::write_frame(&mut write_half, &welcome)
            .await
            .expect("write welcome");

        let snapshot = ChatSnapshot {
            summary,
            records: Vec::new(),
            more_before: None,
            live_text: String::new(),
            live_reasoning: String::new(),
        };
        let _ = gakode_core::write_frame(
            &mut write_half,
            &ServerFrame::Push {
                push: Push::Chat {
                    chat: server_chat.clone(),
                    item: ChatPush::Reset { snapshot },
                },
            },
        )
        .await;

        let mut sent_burst = false;
        loop {
            let frame: Option<ClientFrame> = match gakode_core::read_frame(&mut read_half).await {
                Ok(frame) => frame,
                Err(_) => break,
            };
            let Some(ClientFrame::Request { id, req }) = frame else {
                break;
            };
            let result = match &req {
                ClientRequest::Catalog => ClientResult::Ok {
                    value: ClientResponse::Catalog {
                        catalog: Catalog::default(),
                    },
                },
                _ => ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            };
            if gakode_core::write_frame(&mut write_half, &ServerFrame::Response { id, result })
                .await
                .is_err()
            {
                break;
            }
            if !sent_burst && matches!(req, ClientRequest::ChatWatch { .. }) {
                sent_burst = true;
                for i in 0..deltas {
                    let push = ServerFrame::Push {
                        push: Push::Chat {
                            chat: server_chat.clone(),
                            item: ChatPush::Live {
                                event: LiveEvent::TextDelta {
                                    text: format!(" chunk-{i}"),
                                },
                            },
                        },
                    };
                    if gakode_core::write_frame(&mut write_half, &push)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    let paths = Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.clone(),
        runtime_dir: dir.clone(),
    };
    let client = Client::connect(&paths)
        .await
        .expect("connect to bench socket");

    let mut registry = Registry::new();
    gakode_chatview::register(&mut registry);
    let app = App::new(
        registry,
        ViewSpec::chat(&chat),
        80,
        24,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("registered chat view");

    let (_input_tx, input_rx) = tokio::sync::mpsc::channel(8);
    let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
    let draw_count = Arc::new(AtomicU64::new(0));
    let backend = CountingBackend::new(TestBackend::new(80, 24), draw_count.clone());
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");

    // `App` holds a `Box<dyn View>`, which is not `Send`, so `run_loop` cannot be spawned
    // onto another task (same constraint as gakode-tui's own `run_loop` tests): race it
    // against a periodic stability check directly within this task instead.
    let run_fut = run_loop(&mut terminal, client, app, input_rx, resize_rx);
    tokio::pin!(run_fut);

    let mut last = draw_count.load(Ordering::SeqCst);
    let mut stable_since = Instant::now();
    loop {
        tokio::select! {
            _ = &mut run_fut => break,
            _ = tokio::time::sleep(Duration::from_millis(5)) => {
                let current = draw_count.load(Ordering::SeqCst);
                if current != last {
                    last = current;
                    stable_since = Instant::now();
                } else if stable_since.elapsed() >= Duration::from_millis(50) {
                    break;
                }
            }
        }
        if start.elapsed() >= Duration::from_secs(20) {
            break;
        }
    }
    let elapsed = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
    let final_draws = draw_count.load(Ordering::SeqCst);
    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
    (elapsed, final_draws)
}

/// Returns `(chat_stream, chat_redraw)`: the time to stream and settle a batch of deltas,
/// and how many terminal draws that batch actually took.
pub fn run(runtime: &tokio::runtime::Runtime) -> (Measurement, Measurement) {
    let (elapsed, final_draws) = runtime.block_on(run_burst(DELTAS));
    (ns(elapsed), draws(final_draws))
}
