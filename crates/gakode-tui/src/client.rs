use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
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

pub struct Client {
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

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Outgoing>();
        let (push_tx, push_rx) = mpsc::channel::<Push>(1024);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

        let pending_writer = pending.clone();
        tokio::spawn(async move {
            let mut id: u64 = 0;
            while let Some(Outgoing::Request(req, reply)) = out_rx.recv().await {
                id += 1;
                pending_writer.lock().unwrap().insert(id, reply);
                let frame = ClientFrame::Request { id, req };
                if write_frame(&mut write_half, &frame).await.is_err() {
                    break;
                }
            }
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
        });

        Ok(Client {
            out_tx,
            push_rx: Mutex::new(Some(push_rx)),
        })
    }

    pub async fn request(&self, req: ClientRequest) -> Result<ClientResponse, ServiceError> {
        let (tx, rx) = oneshot::channel();
        if self.out_tx.send(Outgoing::Request(req, tx)).is_err() {
            return Err(ServiceError::Failed {
                message: "disconnected from the daemon".to_string(),
            });
        }
        rx.await.unwrap_or_else(|_| {
            Err(ServiceError::Failed {
                message: "disconnected from the daemon".to_string(),
            })
        })
    }

    pub fn pushes(&mut self) -> mpsc::Receiver<Push> {
        self.push_rx
            .lock()
            .unwrap()
            .take()
            .expect("Client::pushes called once")
    }
}
