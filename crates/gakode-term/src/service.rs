//! `TermService`: the `Terminals` implementation that owns every open PTY,
//! its emulator state and the per-row revision bookkeeping.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use async_trait::async_trait;
use gakode_contracts::{
    Row, ServiceError, TermEffect, TermFrame, TermKind, TermOpen, TermSummary, Terminals,
};
use gakode_core::{InputEvent, ProjectId, TermId};
use pty_process::Size;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex as TokioMutex, broadcast, mpsc, watch};

use crate::emulator::Emulator;
use crate::{keys, mouse, paste, pty};
use alacritty_terminal::vte::ansi::Rgb;

/// Commands for the dedicated writer task that owns the PTY's write half.
/// Resizing needs to reach the real PTY (so the kernel updates its window
/// size and sends `SIGWINCH` to the foreground process group), but
/// `Terminals::resize` is a plain, non-async method, so it cannot itself
/// await the async lock that serialises writes; routing both through one
/// unbounded, fire-and-forget channel keeps writes and resizes in the order
/// they were issued without needing any lock at all on the `resize` path.
enum WriterCmd {
    Write(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// The emulator and every piece of state that must stay consistent with it.
/// Locked as a whole so a reader and a watcher never see a torn mix of
/// revision, flags and snapshot. The row snapshot and `row_rev` are built
/// lazily, by `frame()` alone, so a terminal nobody watches never pays for
/// one.
struct Screen {
    emulator: Emulator,
    /// Bumped on every read from the PTY, whether or not the screen's
    /// content actually changed.
    rev: u64,
    /// The revision `snapshot` and `row_rev` were last built for; equal to
    /// `rev` once `frame()` has caught up.
    rendered_rev: u64,
    /// The revision at or after which a client must treat `frame()` as a
    /// full frame even if it passed a `since`, because a resize or an
    /// alternate-screen switch replaced the whole picture.
    full_since: u64,
    alt_screen: bool,
    cols: u16,
    rows: u16,
    snapshot: Vec<Row>,
    row_rev: Vec<u64>,
}

struct TermHandle {
    id: TermId,
    project: Option<ProjectId>,
    kind: TermKind,
    title: StdMutex<String>,
    default_title: String,
    screen: StdMutex<Screen>,
    writer: mpsc::UnboundedSender<WriterCmd>,
    child: TokioMutex<tokio::process::Child>,
    rev_tx: watch::Sender<u64>,
    exited: StdMutex<Option<i32>>,
    effects: broadcast::Sender<TermEffect>,
}

pub struct TermService {
    terms: StdMutex<HashMap<TermId, Arc<TermHandle>>>,
    list_tx: watch::Sender<Vec<TermSummary>>,
    effects_tx: broadcast::Sender<TermEffect>,
    self_ref: OnceLock<Weak<TermService>>,
}

impl TermService {
    pub fn new() -> Arc<Self> {
        let (list_tx, _) = watch::channel(Vec::new());
        let (effects_tx, _) = broadcast::channel(256);
        let this = Arc::new(Self {
            terms: StdMutex::new(HashMap::new()),
            list_tx,
            effects_tx,
            self_ref: OnceLock::new(),
        });
        let _ = this.self_ref.set(Arc::downgrade(&this));
        this
    }

    fn upgrade(&self) -> Arc<Self> {
        self.self_ref
            .get()
            .and_then(Weak::upgrade)
            .expect("TermService constructed via TermService::new()")
    }

    fn handle(&self, id: &TermId) -> Result<Arc<TermHandle>, ServiceError> {
        self.terms
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or(ServiceError::NotFound)
    }

    fn update_list(&self) {
        let terms = self.terms.lock().unwrap();
        let summaries = terms
            .values()
            .map(|h| TermSummary {
                id: h.id.clone(),
                project: h.project.clone(),
                title: h.title.lock().unwrap().clone(),
                kind: h.kind.clone(),
                exited: *h.exited.lock().unwrap(),
            })
            .collect();
        let _ = self.list_tx.send(summaries);
    }

    /// Exposed for tests: proves that a terminal nobody calls `frame()` on
    /// never builds a screen snapshot.
    pub fn snapshot_builds(&self, id: &TermId) -> Result<u64, ServiceError> {
        let handle = self.handle(id)?;
        Ok(handle.screen.lock().unwrap().emulator.snapshot_builds())
    }
}

fn handle_event(handle: &TermHandle, event: alacritty_terminal::event::Event) {
    use alacritty_terminal::event::Event;
    match event {
        Event::Bell => {
            let _ = handle.effects.send(TermEffect::Bell {
                term: handle.id.clone(),
            });
        }
        Event::ClipboardStore(_, text) => {
            let _ = handle.effects.send(TermEffect::Clipboard {
                term: handle.id.clone(),
                text,
            });
        }
        // OSC 52 read is always refused: no response is written back.
        Event::ClipboardLoad(_, _) => {}
        Event::PtyWrite(text) => write_bytes(handle, text.as_bytes()),
        Event::ColorRequest(index, format) => {
            let response = format(default_rgb(index));
            write_bytes(handle, response.as_bytes());
        }
        Event::TextAreaSizeRequest(format) => {
            let (cols, rows) = {
                let screen = handle.screen.lock().unwrap();
                (screen.cols, screen.rows)
            };
            let size = alacritty_terminal::event::WindowSize {
                num_lines: rows,
                num_cols: cols,
                cell_width: 0,
                cell_height: 0,
            };
            write_bytes(handle, format(size).as_bytes());
        }
        // Title/ResetTitle are applied synchronously before the revision
        // bump in `spawn_reader`, so that a title-only change is visible at
        // the revision clients are told about; nothing left to do here.
        Event::Title(_) | Event::ResetTitle => {}
        _ => {}
    }
}

fn write_bytes(handle: &TermHandle, bytes: &[u8]) {
    let _ = handle.writer.send(WriterCmd::Write(bytes.to_vec()));
}

/// The only task that ever touches the PTY's write half: serialises writes
/// and resizes in the order they are issued. Ends on its own once every
/// `TermHandle` (and so every sender) referencing this terminal is dropped.
fn spawn_writer(
    mut write_half: pty_process::OwnedWritePty,
    mut commands: mpsc::UnboundedReceiver<WriterCmd>,
) {
    tokio::spawn(async move {
        while let Some(cmd) = commands.recv().await {
            match cmd {
                WriterCmd::Write(bytes) => {
                    let _ = write_half.write_all(&bytes).await;
                }
                WriterCmd::Resize { cols, rows } => {
                    let _ = write_half.resize(Size::new(rows, cols));
                }
            }
        }
    });
}

fn default_rgb(index: usize) -> Rgb {
    const PALETTE: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 0, 0),
        (0, 205, 0),
        (205, 205, 0),
        (0, 0, 238),
        (205, 0, 205),
        (0, 205, 205),
        (229, 229, 229),
        (127, 127, 127),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (92, 92, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    let (r, g, b) = match index {
        0..=15 => PALETTE[index],
        256 => (255, 255, 255),
        257 => (0, 0, 0),
        258 => (255, 255, 255),
        _ => (0, 0, 0),
    };
    Rgb { r, g, b }
}

fn spawn_reader(
    handle: Arc<TermHandle>,
    mut reader: pty_process::OwnedReadPty,
    service: Arc<TermService>,
) {
    tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // One critical section: advance, take events, apply
                    // title changes, bump the revision and, when the
                    // alternate screen flag changed, mark this as the point
                    // from which `since` is too old for an incremental
                    // diff. No row snapshot is built here; `frame()` builds
                    // it lazily, only when someone actually asks.
                    let events = {
                        let mut screen = handle.screen.lock().unwrap();
                        screen.emulator.advance(&buf[..n]);
                        let events = screen.emulator.take_events();
                        for event in &events {
                            use alacritty_terminal::event::Event;
                            match event {
                                Event::Title(title) => {
                                    *handle.title.lock().unwrap() = title.clone();
                                }
                                Event::ResetTitle => {
                                    *handle.title.lock().unwrap() = handle.default_title.clone();
                                }
                                _ => {}
                            }
                        }
                        screen.rev += 1;
                        let alt_screen = screen.emulator.alt_screen();
                        if screen.alt_screen != alt_screen {
                            screen.alt_screen = alt_screen;
                            screen.full_since = screen.rev;
                        }
                        let _ = handle.rev_tx.send(screen.rev);
                        events
                    };
                    for event in events {
                        handle_event(&handle, event);
                    }
                }
            }
        }
        let code = {
            let mut child = handle.child.lock().await;
            child.wait().await.ok().and_then(|status| status.code())
        };
        *handle.exited.lock().unwrap() = Some(code.unwrap_or(-1));
        let _ = handle.effects.send(TermEffect::Exited {
            term: handle.id.clone(),
            code,
        });
        service.update_list();
    });
}

#[async_trait]
impl Terminals for TermService {
    fn watch_list(&self) -> watch::Receiver<Vec<TermSummary>> {
        self.list_tx.subscribe()
    }

    async fn open(
        &self,
        open: TermOpen,
        env: BTreeMap<String, String>,
    ) -> Result<TermId, ServiceError> {
        let id = TermId::new();
        let spawned = pty::spawn(&open.kind, &open.cwd, open.cols, open.rows, &env)?;
        let emulator = Emulator::new(open.cols, open.rows, 10_000);
        let (read_half, write_half) = spawned.pty.into_split();
        let (writer_tx, writer_rx) = mpsc::unbounded_channel();
        spawn_writer(write_half, writer_rx);
        // `open()` starts at revision 1 without ever building a snapshot:
        // `rendered_rev` starts below it, so `frame()` builds one lazily the
        // first time someone actually asks.
        let (rev_tx, _) = watch::channel(1u64);
        let default_title = open.title.clone().unwrap_or_default();
        let handle = Arc::new(TermHandle {
            id: id.clone(),
            project: open.project.clone(),
            kind: open.kind.clone(),
            title: StdMutex::new(default_title.clone()),
            default_title,
            screen: StdMutex::new(Screen {
                emulator,
                rev: 1,
                rendered_rev: 0,
                full_since: 1,
                alt_screen: false,
                cols: open.cols,
                rows: open.rows,
                snapshot: Vec::new(),
                row_rev: Vec::new(),
            }),
            writer: writer_tx,
            child: TokioMutex::new(spawned.child),
            rev_tx,
            exited: StdMutex::new(None),
            effects: self.effects_tx.clone(),
        });
        self.terms
            .lock()
            .unwrap()
            .insert(id.clone(), handle.clone());
        self.update_list();
        spawn_reader(handle, read_half, self.upgrade());
        Ok(id)
    }

    fn revision(&self, id: &TermId) -> Result<watch::Receiver<u64>, ServiceError> {
        Ok(self.handle(id)?.rev_tx.subscribe())
    }

    fn frame(&self, id: &TermId, since: Option<u64>) -> Result<TermFrame, ServiceError> {
        let handle = self.handle(id)?;
        let (rev, full, changed, cursor, mouse, cols, rows, scrollback) = {
            let mut screen = handle.screen.lock().unwrap();
            // Build the snapshot lazily, only when it is stale, and record
            // for each row that differs from the previous snapshot the
            // revision it changed at.
            if screen.rendered_rev != screen.rev {
                let rev = screen.rev;
                let new_snapshot = screen.emulator.snapshot();
                screen.row_rev.resize(new_snapshot.len(), 0);
                for (y, row) in new_snapshot.iter().enumerate() {
                    if screen.snapshot.get(y) != Some(row) {
                        screen.row_rev[y] = rev;
                    }
                }
                screen.snapshot = new_snapshot;
                screen.rendered_rev = rev;
            }
            // A `since` from before the last resize or alternate-screen
            // switch cannot be patched incrementally: the client's picture
            // of that revision no longer matches what `changed` would
            // contain, so force a full frame exactly as if `since` had been
            // `None`.
            let full = since.is_none_or(|s| s < screen.full_since);
            let changed = if full {
                screen.snapshot.clone()
            } else {
                let since = since.expect("full is true whenever since is None");
                screen
                    .snapshot
                    .iter()
                    .enumerate()
                    .filter(|(y, _)| screen.row_rev.get(*y).is_some_and(|r| *r > since))
                    .map(|(_, row)| row.clone())
                    .collect()
            };
            (
                screen.rev,
                full,
                changed,
                screen.emulator.cursor(),
                screen.emulator.mouse_enabled(),
                screen.cols,
                screen.rows,
                screen.emulator.scrollback_len(),
            )
        };
        Ok(TermFrame {
            rev,
            full,
            cols,
            rows,
            changed,
            cursor,
            mouse,
            title: handle.title.lock().unwrap().clone(),
            scrollback,
        })
    }

    fn scrollback(&self, id: &TermId, from: u32, count: u16) -> Result<Vec<Row>, ServiceError> {
        let handle = self.handle(id)?;
        Ok(handle
            .screen
            .lock()
            .unwrap()
            .emulator
            .history_rows(from, count))
    }

    async fn input(&self, id: &TermId, event: InputEvent) -> Result<(), ServiceError> {
        let handle = self.handle(id)?;
        let mode = handle.screen.lock().unwrap().emulator.mode();
        let bytes = match event {
            InputEvent::Key { key } => keys::encode(&key, mode),
            InputEvent::Paste { text } => paste::encode(&text, mode),
            InputEvent::Mouse {
                kind,
                button,
                row,
                col,
                mods,
            } => mouse::encode(kind, button, row, col, &mods, mode).unwrap_or_default(),
            InputEvent::Focus { gained } => focus_bytes(gained, mode),
        };
        if !bytes.is_empty() {
            write_bytes(&handle, &bytes);
        }
        Ok(())
    }

    fn resize(&self, id: &TermId, cols: u16, rows: u16) -> Result<(), ServiceError> {
        // A zero-sized resize is nonsensical (and alacritty_terminal's own
        // grid does not support it); ignore it rather than corrupting the
        // terminal's state or the real PTY's window size.
        if cols == 0 || rows == 0 {
            return Ok(());
        }
        let handle = self.handle(id)?;
        {
            let mut screen = handle.screen.lock().unwrap();
            screen.emulator.resize(cols, rows);
            screen.cols = cols;
            screen.rows = rows;
            screen.rev += 1;
            screen.full_since = screen.rev;
            // The old snapshot no longer matches the new size; clearing it
            // makes every row compare as changed the next time `frame()`
            // rebuilds it, on top of `full_since` already forcing a full
            // frame regardless.
            screen.snapshot.clear();
            screen.row_rev.clear();
            let _ = handle.rev_tx.send(screen.rev);
        }
        // Resizes the real PTY too, so the kernel updates what `TIOCGWINSZ`
        // (e.g. `stty size`) reports and sends SIGWINCH to the foreground
        // process group. Sent last, and fire-and-forget: if the writer task
        // has already ended (the terminal was closed concurrently) or the
        // program has already exited, this is simply dropped, never an
        // error that reaches the caller or breaks the service.
        let _ = handle.writer.send(WriterCmd::Resize { cols, rows });
        Ok(())
    }

    fn rename(&self, id: &TermId, title: String) -> Result<(), ServiceError> {
        let handle = self.handle(id)?;
        *handle.title.lock().unwrap() = title;
        self.update_list();
        Ok(())
    }

    async fn close(&self, id: &TermId) -> Result<(), ServiceError> {
        let handle = self
            .terms
            .lock()
            .unwrap()
            .remove(id)
            .ok_or(ServiceError::NotFound)?;
        {
            let mut child = handle.child.lock().await;
            // Kills the whole process group with SIGKILL, which a program
            // cannot trap or ignore (unlike SIGHUP from the PTY hanging
            // up), and which reaps quickly, so this never blocks the rest
            // of the service.
            match child.id() {
                Some(pid) => pty::signal_group(pid, rustix::process::Signal::KILL),
                None => {
                    let _ = child.start_kill();
                }
            }
            let _ = child.wait().await;
        }
        self.update_list();
        Ok(())
    }

    fn side_effects(&self) -> broadcast::Receiver<TermEffect> {
        self.effects_tx.subscribe()
    }

    async fn shutdown(&self) {
        let ids: Vec<TermId> = self.terms.lock().unwrap().keys().cloned().collect();
        for id in ids {
            let _ = Terminals::close(self, &id).await;
        }
    }
}

fn focus_bytes(gained: bool, mode: alacritty_terminal::term::TermMode) -> Vec<u8> {
    if !mode.contains(alacritty_terminal::term::TermMode::FOCUS_IN_OUT) {
        return Vec::new();
    }
    if gained {
        b"\x1b[I".to_vec()
    } else {
        b"\x1b[O".to_vec()
    }
}
