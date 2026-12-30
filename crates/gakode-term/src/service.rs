//! `TermService`: the `Terminals` implementation that owns every open PTY,
//! its emulator state and the per-row revision bookkeeping.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use async_trait::async_trait;
use gakode_contracts::{
    ServiceError, TermEffect, TermFrame, TermKind, TermOpen, TermSummary, Terminals,
};
use gakode_core::{InputEvent, ProjectId, TermId};
use pty_process::Size;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex as TokioMutex, broadcast, mpsc, watch};

use crate::emulator::Emulator;
use crate::{keys, mouse, paste, pty};
use alacritty_terminal::vte::ansi::Rgb;
use gakode_contracts::{Cursor, Row};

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

struct TermHandle {
    id: TermId,
    project: Option<ProjectId>,
    kind: TermKind,
    title: StdMutex<String>,
    default_title: String,
    emulator: StdMutex<Emulator>,
    writer: mpsc::UnboundedSender<WriterCmd>,
    child: TokioMutex<tokio::process::Child>,
    rev_tx: watch::Sender<u64>,
    current_rev: AtomicU64,
    /// The revision at or after which a client must treat `frame()` as a
    /// full frame even if it passed a `since`, because a resize or an
    /// alternate-screen switch replaced the whole picture.
    full_since: AtomicU64,
    previous: StdMutex<Vec<Row>>,
    last_changed: StdMutex<HashMap<u32, u64>>,
    cursor: StdMutex<Option<Cursor>>,
    mouse: AtomicBool,
    alt_screen: AtomicBool,
    cols: AtomicU16,
    rows: AtomicU16,
    scrollback_lines: AtomicU32,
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
}

/// Recomputes the handle's cached state from the emulator and publishes a
/// new revision. `force_full` (also set automatically when the primary/
/// alternate screen flips) clears the per-row change tracking so every
/// currently visible row counts as changed, and records this as the point
/// after which a `since` passed to `frame()` must be treated as too old for
/// an incremental diff, forcing `full = true` there too.
fn bump_revision(handle: &TermHandle, mut force_full: bool) {
    let (snapshot, cursor, mouse_enabled, scrollback, alt_screen) = {
        let em = handle.emulator.lock().unwrap();
        (
            em.snapshot(),
            em.cursor(),
            em.mouse_enabled(),
            em.scrollback_len(),
            em.alt_screen(),
        )
    };
    if handle.alt_screen.swap(alt_screen, Ordering::Relaxed) != alt_screen {
        force_full = true;
    }
    let next = handle.current_rev.fetch_add(1, Ordering::SeqCst) + 1;
    {
        let mut previous = handle.previous.lock().unwrap();
        let mut last_changed = handle.last_changed.lock().unwrap();
        if force_full {
            last_changed.clear();
        }
        for (y, row) in snapshot.iter().enumerate() {
            if force_full || previous.get(y) != Some(row) {
                last_changed.insert(y as u32, next);
            }
        }
        *previous = snapshot;
    }
    if force_full {
        handle.full_since.store(next, Ordering::Relaxed);
    }
    *handle.cursor.lock().unwrap() = cursor;
    handle.mouse.store(mouse_enabled, Ordering::Relaxed);
    handle.scrollback_lines.store(scrollback, Ordering::Relaxed);
    let _ = handle.rev_tx.send(next);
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
            let size = alacritty_terminal::event::WindowSize {
                num_lines: handle.rows.load(Ordering::Relaxed),
                num_cols: handle.cols.load(Ordering::Relaxed),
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
                    let events = {
                        let mut em = handle.emulator.lock().unwrap();
                        em.advance(&buf[..n]);
                        em.take_events()
                    };
                    // Applied before the bump so a title-only change is
                    // visible at the revision clients get told about.
                    for event in &events {
                        use alacritty_terminal::event::Event;
                        match event {
                            Event::Title(title) => *handle.title.lock().unwrap() = title.clone(),
                            Event::ResetTitle => {
                                *handle.title.lock().unwrap() = handle.default_title.clone();
                            }
                            _ => {}
                        }
                    }
                    bump_revision(&handle, false);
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
        let (rev_tx, _) = watch::channel(0u64);
        let default_title = open.title.clone().unwrap_or_default();
        let handle = Arc::new(TermHandle {
            id: id.clone(),
            project: open.project.clone(),
            kind: open.kind.clone(),
            title: StdMutex::new(default_title.clone()),
            default_title,
            emulator: StdMutex::new(emulator),
            writer: writer_tx,
            child: TokioMutex::new(spawned.child),
            rev_tx,
            current_rev: AtomicU64::new(0),
            full_since: AtomicU64::new(0),
            previous: StdMutex::new(Vec::new()),
            last_changed: StdMutex::new(HashMap::new()),
            cursor: StdMutex::new(None),
            mouse: AtomicBool::new(false),
            alt_screen: AtomicBool::new(false),
            cols: AtomicU16::new(open.cols),
            rows: AtomicU16::new(open.rows),
            scrollback_lines: AtomicU32::new(0),
            exited: StdMutex::new(None),
            effects: self.effects_tx.clone(),
        });
        self.terms
            .lock()
            .unwrap()
            .insert(id.clone(), handle.clone());
        bump_revision(&handle, true);
        self.update_list();
        spawn_reader(handle, read_half, self.upgrade());
        Ok(id)
    }

    fn revision(&self, id: &TermId) -> Result<watch::Receiver<u64>, ServiceError> {
        Ok(self.handle(id)?.rev_tx.subscribe())
    }

    fn frame(&self, id: &TermId, since: Option<u64>) -> Result<TermFrame, ServiceError> {
        let handle = self.handle(id)?;
        let rev = handle.current_rev.load(Ordering::SeqCst);
        // A `since` from before the last resize or alternate-screen switch
        // cannot be patched incrementally: the client's picture of that
        // revision no longer matches what `changed` would contain, so force
        // a full frame exactly as if `since` had been `None`.
        let full = since.is_none_or(|s| s < handle.full_since.load(Ordering::Relaxed));
        let previous = handle.previous.lock().unwrap();
        let changed = if full {
            previous.clone()
        } else {
            let since = since.expect("full is true whenever since is None");
            let last_changed = handle.last_changed.lock().unwrap();
            previous
                .iter()
                .filter(|row| last_changed.get(&row.y).is_some_and(|r| *r > since))
                .cloned()
                .collect()
        };
        drop(previous);
        Ok(TermFrame {
            rev,
            full,
            cols: handle.cols.load(Ordering::Relaxed),
            rows: handle.rows.load(Ordering::Relaxed),
            changed,
            cursor: handle.cursor.lock().unwrap().clone(),
            mouse: handle.mouse.load(Ordering::Relaxed),
            title: handle.title.lock().unwrap().clone(),
            scrollback: handle.scrollback_lines.load(Ordering::Relaxed),
        })
    }

    fn scrollback(&self, id: &TermId, from: u32, count: u16) -> Result<Vec<Row>, ServiceError> {
        let handle = self.handle(id)?;
        Ok(handle.emulator.lock().unwrap().history_rows(from, count))
    }

    async fn input(&self, id: &TermId, event: InputEvent) -> Result<(), ServiceError> {
        let handle = self.handle(id)?;
        let mode = handle.emulator.lock().unwrap().mode();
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
        handle.emulator.lock().unwrap().resize(cols, rows);
        handle.cols.store(cols, Ordering::Relaxed);
        handle.rows.store(rows, Ordering::Relaxed);
        bump_revision(&handle, true);
        // Resizes the real PTY too, so the kernel updates what `TIOCGWINSZ`
        // (e.g. `stty size`) reports and sends SIGWINCH to the foreground
        // process group. Fire-and-forget: if the writer task has already
        // ended (the terminal was closed concurrently) or the program has
        // already exited, this is simply dropped, never an error that
        // reaches the caller or breaks the service.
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
