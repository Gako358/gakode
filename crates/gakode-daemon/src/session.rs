use crate::dispatch;
use crate::shared::Shared;
use gakode_contracts::{
    ChatPush, ChatSnapshot, ClientFrame, ClientRequest, ClientResponse, ClientResult, NoticeLevel,
    PROTOCOL, Push, ServerFrame, ServiceError,
};
use gakode_core::{ChatId, TermId, read_frame, write_frame};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

pub(crate) const BUILD: &str = env!("CARGO_PKG_VERSION");
const CHAT_HISTORY_LIMIT: usize = 200;
const TERM_FRAME_MIN_INTERVAL_MS: u64 = 16;
/// Bounded per-client outgoing queue: "No unbounded queue... the daemon never
/// waits for a client" (Required behaviour, "Slow client").
pub(crate) const OUTGOING_CAPACITY: usize = 64;

/// IF-13's `Hello.env` allowlist, enforced on the daemon side too.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "SHELL",
    "EDITOR",
    "LANG",
    "LC_ALL",
    "TERM_PROGRAM",
    "COLORTERM",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "SSH_AUTH_SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
];

fn filter_env(env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.into_iter()
        .filter(|(k, _)| ENV_ALLOWLIST.contains(&k.as_str()))
        .collect()
}

pub(crate) struct ClientWriter {
    tx: mpsc::Sender<ServerFrame>,
}

impl ClientWriter {
    pub(crate) fn spawn(write_half: OwnedWriteHalf) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(OUTGOING_CAPACITY);
        tokio::spawn(run_writer(write_half, rx));
        Arc::new(Self { tx })
    }

    /// Reliable delivery: waits for room in this client's own outgoing queue.
    /// Only ever blocks the caller's own task, never another client, since each
    /// client has its own queue and writer task. Used for responses, the
    /// handshake, and the full snapshot a watch pushes before incremental
    /// changes.
    pub(crate) async fn send(&self, frame: ServerFrame) -> Result<(), ()> {
        self.tx.send(frame).await.map_err(|_| ())
    }

    /// Best-effort delivery: never waits. Drops the frame if this client's queue
    /// is full instead of delaying delivery to every other client. Used by code
    /// that fans a single event out to every connected client (notices, bell,
    /// clipboard).
    pub(crate) fn push(&self, frame: ServerFrame) -> bool {
        self.tx.try_send(frame).is_ok()
    }
}

async fn run_writer(mut w: OwnedWriteHalf, mut rx: mpsc::Receiver<ServerFrame>) {
    while let Some(frame) = rx.recv().await {
        if write_frame(&mut w, &frame).await.is_err() {
            break;
        }
    }
}

pub(crate) fn peer_allowed(own_uid: u32, peer_uid: u32) -> bool {
    own_uid == peer_uid
}

pub(crate) fn self_uid() -> std::io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata("/proc/self")?.uid())
}

fn daemon_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("gakode"))
}

/// `TermInput`, `TermResize` and `ChatSend` must run in the order the client
/// sent them (resizing or typing out of order would corrupt terminal/chat
/// state); every other request may run concurrently with the others.
fn is_ordered(req: &ClientRequest) -> bool {
    matches!(
        req,
        ClientRequest::TermInput { .. }
            | ClientRequest::TermResize { .. }
            | ClientRequest::ChatSend { .. }
    )
}

#[derive(Default)]
struct ClientSubs {
    overview: Option<JoinHandle<()>>,
    chats: HashMap<ChatId, JoinHandle<()>>,
    terms: HashMap<TermId, JoinHandle<()>>,
}

impl ClientSubs {
    fn abort_all(&mut self) {
        if let Some(h) = self.overview.take() {
            h.abort();
        }
        for (_, h) in self.chats.drain() {
            h.abort();
        }
        for (_, h) in self.terms.drain() {
            h.abort();
        }
    }
}

pub(crate) async fn handle(shared: Arc<Shared>, stream: UnixStream, own_uid: u32) {
    let peer_uid = match stream.peer_cred() {
        Ok(cred) => cred.uid(),
        Err(_) => return,
    };
    if !peer_allowed(own_uid, peer_uid) {
        return;
    }
    let (read_half, write_half) = stream.into_split();
    let writer = ClientWriter::spawn(write_half);
    let client_id = shared.next_client_id();
    shared
        .clients
        .lock()
        .unwrap()
        .insert(client_id, writer.clone());

    run_client(&shared, client_id, read_half, writer).await;

    shared.clients.lock().unwrap().remove(&client_id);
    shared.focus.clear(client_id);
    let watched_terms: Vec<TermId> = {
        let watchers = shared.term_watchers.lock().unwrap();
        watchers
            .iter()
            .filter(|(_, ids)| ids.contains(&client_id))
            .map(|(term, _)| term.clone())
            .collect()
    };
    for term in watched_terms {
        if let Some(ids) = shared.term_watchers.lock().unwrap().get_mut(&term) {
            ids.remove(&client_id);
        }
        handle_term_leave(&shared, &term, client_id);
    }
}

/// A client stopped watching `term` (unwatch or disconnect, with `term_watchers`
/// already updated): hands leadership of its size to another remaining watcher.
fn handle_term_leave(shared: &Arc<Shared>, term: &TermId, client_id: u64) {
    let remaining = shared
        .term_watchers
        .lock()
        .unwrap()
        .get(term)
        .cloned()
        .unwrap_or_default();
    let resize_to = shared
        .term_size
        .lock()
        .unwrap()
        .leave(term, client_id, &remaining);
    if let Some((cols, rows)) = resize_to {
        let _ = shared.parts.terminals.resize(term, cols, rows);
    }
}

async fn run_client(
    shared: &Arc<Shared>,
    client_id: u64,
    mut reader: OwnedReadHalf,
    writer: Arc<ClientWriter>,
) {
    let mut handshaked = false;
    let subs: Arc<Mutex<ClientSubs>> = Arc::new(Mutex::new(ClientSubs::default()));
    let (ordered_tx, ordered_rx) = mpsc::unbounded_channel();
    let ordered_handle = tokio::spawn(run_ordered(
        shared.clone(),
        client_id,
        writer.clone(),
        ordered_rx,
    ));

    loop {
        let frame = match read_frame::<ClientFrame, _>(&mut reader).await {
            Ok(Some(f)) => f,
            _ => break,
        };
        match frame {
            ClientFrame::Hello { protocol, env, .. } if !handshaked => {
                handshaked = true;
                if protocol != PROTOCOL {
                    let _ = writer
                        .send(ServerFrame::Mismatch {
                            protocol: PROTOCOL,
                            build: BUILD.to_string(),
                            exe: daemon_exe(),
                        })
                        .await;
                    break;
                }
                let env = filter_env(env);
                *shared.env.lock().unwrap() = env.clone();
                shared.parts.projects.set_client_env(env);
                let _ = writer
                    .send(ServerFrame::Welcome {
                        protocol: PROTOCOL,
                        build: BUILD.to_string(),
                        exe: daemon_exe(),
                        pid: std::process::id(),
                    })
                    .await;
            }
            // A second Hello, or any frame type this match does not name, is a
            // protocol violation once past the two expected shapes below.
            ClientFrame::Hello { .. } => break,
            ClientFrame::Request { id, req: _ } if !handshaked => {
                // Every request gets an answer, even one sent before the
                // handshake completed.
                let _ = writer
                    .send(ServerFrame::Response {
                        id,
                        result: ClientResult::Err {
                            error: ServiceError::Invalid {
                                message: "Hello is required first".to_string(),
                            },
                        },
                    })
                    .await;
                break;
            }
            ClientFrame::Request { id, req } => {
                if is_ordered(&req) {
                    let _ = ordered_tx.send((id, req));
                } else {
                    let shared = shared.clone();
                    let writer = writer.clone();
                    let subs = subs.clone();
                    tokio::spawn(async move {
                        handle_request(&shared, client_id, &writer, &subs, id, req).await;
                    });
                }
            }
        }
    }
    ordered_handle.abort();
    subs.lock().unwrap().abort_all();
}

/// Processes `TermInput`, `TermResize` and `ChatSend` strictly in the order the
/// client sent them, while every other request (dispatched from `run_client`)
/// runs concurrently.
async fn run_ordered(
    shared: Arc<Shared>,
    client_id: u64,
    writer: Arc<ClientWriter>,
    mut rx: mpsc::UnboundedReceiver<(u64, ClientRequest)>,
) {
    while let Some((id, req)) = rx.recv().await {
        let result = dispatch::dispatch(&shared, client_id, req).await;
        respond(&writer, id, dispatch::to_result(result)).await;
    }
}

async fn respond(writer: &Arc<ClientWriter>, id: u64, result: ClientResult) {
    let _ = writer.send(ServerFrame::Response { id, result }).await;
}

async fn handle_request(
    shared: &Arc<Shared>,
    client_id: u64,
    writer: &Arc<ClientWriter>,
    subs: &Arc<Mutex<ClientSubs>>,
    id: u64,
    req: ClientRequest,
) {
    match req {
        ClientRequest::WatchOverview => {
            respond(
                writer,
                id,
                ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            )
            .await;
            let rx = shared.overview_rx.clone();
            let handle = tokio::spawn(push_overview(rx, writer.clone()));
            if let Some(old) = subs.lock().unwrap().overview.replace(handle) {
                old.abort();
            }
        }
        ClientRequest::ChatWatch { chat } => match shared
            .parts
            .chats
            .subscribe(&chat, CHAT_HISTORY_LIMIT)
            .await
        {
            Ok((snapshot, rx)) => {
                respond(
                    writer,
                    id,
                    ClientResult::Ok {
                        value: ClientResponse::Done,
                    },
                )
                .await;
                let chats = shared.parts.chats.clone();
                let handle =
                    tokio::spawn(push_chat(chat.clone(), snapshot, rx, chats, writer.clone()));
                if let Some(old) = subs.lock().unwrap().chats.insert(chat, handle) {
                    old.abort();
                }
            }
            Err(err) => {
                respond(writer, id, ClientResult::Err { error: err }).await;
            }
        },
        ClientRequest::ChatUnwatch { chat } => {
            if let Some(h) = subs.lock().unwrap().chats.remove(&chat) {
                h.abort();
            }
            respond(
                writer,
                id,
                ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            )
            .await;
        }
        ClientRequest::TermWatch { term, cols, rows } => {
            let resize_to = shared
                .term_size
                .lock()
                .unwrap()
                .watch(&term, client_id, cols, rows);
            if let Some((cols, rows)) = resize_to {
                let _ = shared.parts.terminals.resize(&term, cols, rows);
            }
            respond(
                writer,
                id,
                ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            )
            .await;
            shared
                .term_watchers
                .lock()
                .unwrap()
                .entry(term.clone())
                .or_default()
                .insert(client_id);
            let terminals = shared.parts.terminals.clone();
            let handle = tokio::spawn(push_term(term.clone(), terminals, writer.clone()));
            if let Some(old) = subs.lock().unwrap().terms.insert(term, handle) {
                old.abort();
            }
        }
        ClientRequest::TermUnwatch { term } => {
            if let Some(h) = subs.lock().unwrap().terms.remove(&term) {
                h.abort();
            }
            if let Some(ids) = shared.term_watchers.lock().unwrap().get_mut(&term) {
                ids.remove(&client_id);
            }
            handle_term_leave(shared, &term, client_id);
            respond(
                writer,
                id,
                ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            )
            .await;
        }
        ClientRequest::Focus { chat, active } => {
            shared.focus.set(client_id, chat, active);
            respond(
                writer,
                id,
                ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            )
            .await;
        }
        other => {
            let result = dispatch::dispatch(shared, client_id, other).await;
            respond(writer, id, dispatch::to_result(result)).await;
        }
    }
}

/// Best-effort fan-out to every connected client (one event, e.g. a notice,
/// bell or clipboard update). Never awaits a client's socket, so one that
/// stopped reading cannot delay delivery to the others.
pub(crate) fn notify_all(shared: &Arc<Shared>, level: NoticeLevel, text: &str) {
    let writers: Vec<_> = shared.clients.lock().unwrap().values().cloned().collect();
    for w in writers {
        w.push(ServerFrame::Push {
            push: Push::Notice {
                level,
                text: text.to_string(),
            },
        });
    }
}

async fn push_overview(
    mut rx: watch::Receiver<gakode_contracts::Overview>,
    writer: Arc<ClientWriter>,
) {
    loop {
        let overview = rx.borrow().clone();
        if writer
            .send(ServerFrame::Push {
                push: Push::Overview { overview },
            })
            .await
            .is_err()
        {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn push_chat(
    chat: ChatId,
    mut snapshot: ChatSnapshot,
    mut rx: broadcast::Receiver<ChatPush>,
    chats: Arc<dyn gakode_contracts::Chats>,
    writer: Arc<ClientWriter>,
) {
    loop {
        if writer
            .send(ServerFrame::Push {
                push: Push::Chat {
                    chat: chat.clone(),
                    item: ChatPush::Reset { snapshot },
                },
            })
            .await
            .is_err()
        {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(item) => {
                    if writer
                        .send(ServerFrame::Push {
                            push: Push::Chat {
                                chat: chat.clone(),
                                item,
                            },
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
        match chats.subscribe(&chat, CHAT_HISTORY_LIMIT).await {
            Ok((new_snapshot, new_rx)) => {
                snapshot = new_snapshot;
                rx = new_rx;
            }
            Err(_) => return,
        }
    }
}

async fn push_term(
    term: TermId,
    terminals: Arc<dyn gakode_contracts::Terminals>,
    writer: Arc<ClientWriter>,
) {
    let mut rx = match terminals.revision(&term) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut since: Option<u64> = None;
    loop {
        let frame = match terminals.frame(&term, since) {
            Ok(f) => f,
            Err(_) => return,
        };
        since = Some(frame.rev);
        if writer
            .send(ServerFrame::Push {
                push: Push::Term {
                    term: term.clone(),
                    frame,
                },
            })
            .await
            .is_err()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(TERM_FRAME_MIN_INTERVAL_MS)).await;
        if rx.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_uid_is_allowed() {
        assert!(peer_allowed(1000, 1000));
    }

    #[test]
    fn different_uid_is_refused() {
        assert!(!peer_allowed(1000, 1001));
    }

    #[test]
    fn env_allowlist_drops_everything_else() {
        let env: BTreeMap<String, String> = [
            ("PATH", "/bin"),
            ("SECRET_TOKEN", "x"),
            ("EDITOR", "nvim"),
            ("HOME", "/home/u"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let filtered = filter_env(env);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered.get("PATH").map(String::as_str), Some("/bin"));
        assert_eq!(filtered.get("EDITOR").map(String::as_str), Some("nvim"));
        assert!(!filtered.contains_key("SECRET_TOKEN"));
        assert!(!filtered.contains_key("HOME"));
    }

    #[test]
    fn ordered_requests_are_exactly_term_input_resize_and_chat_send() {
        use gakode_core::{ChatId, InputEvent, TermId};
        assert!(is_ordered(&ClientRequest::ChatSend {
            chat: ChatId::from("c-1"),
            input: vec![]
        }));
        assert!(is_ordered(&ClientRequest::TermResize {
            term: TermId::from("m-1"),
            cols: 1,
            rows: 1
        }));
        assert!(is_ordered(&ClientRequest::TermInput {
            term: TermId::from("m-1"),
            event: InputEvent::Focus { gained: true }
        }));
        assert!(!is_ordered(&ClientRequest::WatchOverview));
        assert!(!is_ordered(&ClientRequest::ChatCancel {
            chat: ChatId::from("c-1")
        }));
    }
}
