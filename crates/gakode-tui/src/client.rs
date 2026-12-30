use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gakode_contracts::{
    ClientFrame, ClientRequest, ClientResponse, ClientResult, PROTOCOL, Push, ServerFrame,
    ServiceError,
};
use gakode_core::{FrameError, Paths, read_frame, write_frame};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

const ALLOWED_ENV: &[&str] = &[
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

#[derive(Debug)]
pub enum ClientError {
    NotRunning,
    Mismatch { exe: PathBuf, build: String },
    Io(io::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotRunning => write!(f, "daemon is not running"),
            ClientError::Mismatch { exe, build } => {
                write!(f, "protocol mismatch, daemon at {exe:?} build {build}")
            }
            ClientError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        ClientError::Io(e)
    }
}

fn frame_err(e: FrameError) -> ClientError {
    match e {
        FrameError::Io(e) => ClientError::Io(e),
        FrameError::TooLarge(n) => ClientError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {n}"),
        )),
        FrameError::Json(e) => ClientError::Io(io::Error::new(io::ErrorKind::InvalidData, e)),
        FrameError::Truncated => ClientError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated frame",
        )),
    }
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<ClientResponse, ServiceError>>>>>;

enum Outgoing {
    Request(
        ClientRequest,
        oneshot::Sender<Result<ClientResponse, ServiceError>>,
    ),
}

fn disconnected_error() -> ServiceError {
    ServiceError::Failed {
        message: "disconnected from the daemon".to_string(),
    }
}

async fn await_response(
    rx: oneshot::Receiver<Result<ClientResponse, ServiceError>>,
) -> Result<ClientResponse, ServiceError> {
    rx.await.unwrap_or_else(|_| Err(disconnected_error()))
}

#[cfg(test)]
type EnqueueHook = Arc<dyn Fn(ClientRequest) + Send + Sync>;

pub struct Client {
    #[cfg(test)]
    pub(crate) enqueue_hook: Option<EnqueueHook>,
    out_tx: mpsc::UnboundedSender<Outgoing>,
    push_rx: Mutex<Option<mpsc::Receiver<Push>>>,
}

fn allowed_env() -> std::collections::BTreeMap<String, String> {
    ALLOWED_ENV
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|v| (name.to_string(), v)))
        .collect()
}

fn build_string() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

async fn handshake<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(), ClientError> {
    let hello = ClientFrame::Hello {
        protocol: PROTOCOL,
        build: build_string(),
        env: allowed_env(),
    };
    write_frame(writer, &hello).await.map_err(frame_err)?;
    let welcome: Option<ServerFrame> = read_frame(reader).await.map_err(frame_err)?;
    match welcome {
        Some(ServerFrame::Welcome { .. }) => Ok(()),
        Some(ServerFrame::Mismatch { exe, build, .. }) => Err(ClientError::Mismatch { exe, build }),
        _ => Err(ClientError::NotRunning),
    }
}

fn local_write_error(error: FrameError) -> ServiceError {
    ServiceError::Failed {
        message: error.to_string(),
    }
}

fn spawn_io_tasks<R, W>(
    mut read_half: R,
    mut write_half: W,
    mut out_rx: mpsc::UnboundedReceiver<Outgoing>,
    push_tx: mpsc::Sender<Push>,
    pending: Pending,
    connected: Arc<AtomicBool>,
    reader_shutdown: Option<oneshot::Sender<()>>,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let pending_writer = pending.clone();
    let connected_writer = connected.clone();
    let writer_task = tokio::spawn(async move {
        let mut id: u64 = 0;
        while let Some(Outgoing::Request(req, reply)) = out_rx.recv().await {
            if !connected_writer.load(Ordering::Acquire) {
                let _ = reply.send(Err(disconnected_error()));
                continue;
            }

            id += 1;
            {
                let mut pending = pending_writer.lock().unwrap();
                if !connected_writer.load(Ordering::Acquire) {
                    let _ = reply.send(Err(disconnected_error()));
                    continue;
                }
                pending.insert(id, reply);
            }

            let frame = ClientFrame::Request { id, req };
            match write_frame(&mut write_half, &frame).await {
                Ok(()) => {}
                Err(FrameError::Io(_)) => {
                    connected_writer.store(false, Ordering::Release);
                    break;
                }
                Err(error) => {
                    if let Some(tx) = pending_writer.lock().unwrap().remove(&id) {
                        let _ = tx.send(Err(local_write_error(error)));
                    }
                }
            }
        }
        pending_writer.lock().unwrap().clear();
    });

    tokio::spawn(async move {
        loop {
            match read_frame::<ServerFrame, _>(&mut read_half).await {
                Ok(Some(ServerFrame::Response { id, result })) => {
                    if let Some(tx) = pending.lock().unwrap().remove(&id) {
                        let _ = tx.send(match result {
                            ClientResult::Ok { value } => Ok(value),
                            ClientResult::Err { error } => Err(error),
                        });
                    }
                }
                Ok(Some(ServerFrame::Push { push })) => {
                    if push_tx.send(push).await.is_err() {
                        break;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        connected.store(false, Ordering::Release);
        pending.lock().unwrap().clear();
        writer_task.abort();
        let _ = writer_task.await;
        if let Some(shutdown) = reader_shutdown {
            let _ = shutdown.send(());
        }
    });
}

impl Client {
    pub async fn connect(paths: &Paths) -> Result<Client, ClientError> {
        let socket = paths.socket();
        let stream = UnixStream::connect(&socket)
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                    ClientError::NotRunning
                }
                _ => ClientError::Io(e),
            })?;
        let (mut read_half, mut write_half) = stream.into_split();
        handshake(&mut read_half, &mut write_half).await?;

        let (out_tx, out_rx) = mpsc::unbounded_channel::<Outgoing>();
        let (push_tx, push_rx) = mpsc::channel::<Push>(1024);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let connected = Arc::new(AtomicBool::new(true));

        spawn_io_tasks(
            read_half, write_half, out_rx, push_tx, pending, connected, None,
        );

        Ok(Client {
            #[cfg(test)]
            enqueue_hook: None,
            out_tx,
            push_rx: Mutex::new(Some(push_rx)),
        })
    }

    pub(crate) fn enqueue(
        &self,
        req: ClientRequest,
    ) -> oneshot::Receiver<Result<ClientResponse, ServiceError>> {
        let (tx, rx) = oneshot::channel();
        #[cfg(test)]
        let hook_req = req.clone();
        if self.out_tx.send(Outgoing::Request(req, tx)).is_err() {
            return rx;
        }
        #[cfg(test)]
        if let Some(hook) = &self.enqueue_hook {
            hook(hook_req);
        }
        rx
    }

    pub(crate) async fn await_enqueued(
        rx: oneshot::Receiver<Result<ClientResponse, ServiceError>>,
    ) -> Result<ClientResponse, ServiceError> {
        await_response(rx).await
    }

    pub async fn request(&self, req: ClientRequest) -> Result<ClientResponse, ServiceError> {
        Self::await_enqueued(self.enqueue(req)).await
    }

    pub fn pushes(&mut self) -> mpsc::Receiver<Push> {
        self.push_rx
            .lock()
            .unwrap()
            .take()
            .expect("Client::pushes called once")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io;
    use tokio::time::{Duration, timeout};

    fn send_request(chat: &str, text: String) -> ClientRequest {
        ClientRequest::ChatSend {
            chat: gakode_core::ChatId::from(chat),
            input: vec![gakode_contracts::Part::Text { text }],
        }
    }

    #[tokio::test]
    async fn dropped_reply_and_closed_writer_report_disconnection() {
        let (out_tx, mut writer) = mpsc::unbounded_channel();
        let client = Client {
            enqueue_hook: None,
            out_tx,
            push_rx: Mutex::new(None),
        };
        let pending = client.enqueue(send_request("c-disconnect", "x".into()));
        drop(writer.try_recv().expect("synchronously queued request"));
        drop(writer);
        for result in [
            Client::await_enqueued(pending).await,
            Client::await_enqueued(client.enqueue(send_request("c-disconnect", "x".into()))).await,
            client
                .request(send_request("c-disconnect", "x".into()))
                .await,
        ] {
            assert!(matches!(
                result,
                Err(ServiceError::Failed { message }) if message == "disconnected from the daemon"
            ));
        }
    }

    #[tokio::test]
    async fn reader_shutdown_rejects_late_requests_after_peer_write_half_closes() {
        let (client_stream, server_stream) = io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let (_server_read, mut server_write) = tokio::io::split(server_stream);

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (push_tx, _push_rx) = mpsc::channel::<Push>(1);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let connected = Arc::new(AtomicBool::new(true));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        spawn_io_tasks(
            client_read,
            client_write,
            out_rx,
            push_tx,
            pending,
            connected,
            Some(shutdown_tx),
        );

        let client = Client {
            enqueue_hook: None,
            out_tx,
            push_rx: Mutex::new(None),
        };

        use tokio::io::AsyncWriteExt;

        server_write
            .shutdown()
            .await
            .expect("server write half shutdown");
        drop(server_write);
        timeout(Duration::from_secs(1), shutdown_rx)
            .await
            .expect("reader shutdown should complete")
            .expect("reader task should signal shutdown");

        let result = timeout(
            Duration::from_secs(1),
            client.request(send_request("c-late", "after-read-eof".into())),
        )
        .await
        .expect("late request should not hang");
        assert!(matches!(
            result,
            Err(ServiceError::Failed { message }) if message == "disconnected from the daemon"
        ));
    }

    #[tokio::test]
    async fn reader_eof_aborts_backpressured_writer_and_releases_queued_requests() {
        let (client_stream, server_stream) = io::duplex(128);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let (_server_read, mut server_write) = tokio::io::split(server_stream);

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (push_tx, _push_rx) = mpsc::channel::<Push>(1);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let pending_state = pending.clone();
        let connected = Arc::new(AtomicBool::new(true));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        spawn_io_tasks(
            client_read,
            client_write,
            out_rx,
            push_tx,
            pending,
            connected,
            Some(shutdown_tx),
        );

        let client = Client {
            enqueue_hook: None,
            out_tx,
            push_rx: Mutex::new(None),
        };

        let blocked = client.enqueue(send_request("c-blocked", "x".repeat(256 * 1024)));
        let queued = client.enqueue(send_request("c-queued", "queued".into()));

        timeout(Duration::from_secs(1), async {
            loop {
                if pending_state.lock().unwrap().len() == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("writer should pick first request before EOF");

        use tokio::io::AsyncWriteExt;

        server_write
            .shutdown()
            .await
            .expect("server write half shutdown");
        drop(server_write);

        timeout(Duration::from_secs(1), shutdown_rx)
            .await
            .expect("reader shutdown should complete")
            .expect("reader task should signal shutdown");

        for pending in [blocked, queued] {
            let result = timeout(Duration::from_secs(1), Client::await_enqueued(pending))
                .await
                .expect("request should not hang after EOF");
            assert!(matches!(
                result,
                Err(ServiceError::Failed { message }) if message == "disconnected from the daemon"
            ));
        }

        let late = timeout(
            Duration::from_secs(1),
            client.request(send_request("c-late", "after-read-eof".into())),
        )
        .await
        .expect("late request should not hang");
        assert!(matches!(
            late,
            Err(ServiceError::Failed { message }) if message == "disconnected from the daemon"
        ));
    }

    #[tokio::test]
    async fn oversized_request_does_not_clear_other_pending_replies() {
        let (client_stream, server_stream) = io::duplex(16 * 1024);
        let (client_read, client_write) = tokio::io::split(client_stream);
        let (mut server_read, mut server_write) = tokio::io::split(server_stream);

        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (push_tx, _push_rx) = mpsc::channel::<Push>(1);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let connected = Arc::new(AtomicBool::new(true));
        spawn_io_tasks(
            client_read,
            client_write,
            out_rx,
            push_tx,
            pending,
            connected,
            None,
        );

        let client = Client {
            enqueue_hook: None,
            out_tx,
            push_rx: Mutex::new(None),
        };

        let pending_ok = client.enqueue(send_request("c-ok", "small".into()));

        let request_id = match read_frame::<ClientFrame, _>(&mut server_read)
            .await
            .expect("first request frame read")
            .expect("first request frame present")
        {
            ClientFrame::Request { id, .. } => id,
            frame => panic!("expected request frame, got {frame:?}"),
        };

        let oversized_result = client
            .request(send_request(
                "c-big",
                "x".repeat(gakode_core::MAX_FRAME + 1),
            ))
            .await;
        assert!(matches!(
            oversized_result,
            Err(ServiceError::Failed { message }) if message.contains("exceeds the")
        ));

        write_frame(
            &mut server_write,
            &ServerFrame::Response {
                id: request_id,
                result: ClientResult::Ok {
                    value: ClientResponse::Done,
                },
            },
        )
        .await
        .expect("send response for original pending request");

        let pending_ok_result = Client::await_enqueued(pending_ok).await;
        assert_eq!(pending_ok_result, Ok(ClientResponse::Done));
    }
}
