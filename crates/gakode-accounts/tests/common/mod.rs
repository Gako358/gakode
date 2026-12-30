//! A minimal hand-rolled HTTP/1.1 server for tests, so gakode-accounts never
//! needs a mocking dependency beyond its own `reqwest`: pushed [`FakeResponse`]
//! values are served to incoming connections in order.
//!
//! Each integration test file under `tests/` compiles this module into its
//! own binary and uses only part of it, so unused items here are expected.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct FakeResponse {
    pub status: u16,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct CapturedRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl FakeResponse {
    pub fn json(status: u16, body: serde_json::Value) -> Self {
        Self {
            status,
            body: body.to_string(),
            headers: Vec::new(),
        }
    }

    pub fn redirect(location: &str) -> Self {
        Self {
            status: 302,
            body: String::new(),
            headers: vec![("Location".to_string(), location.to_string())],
        }
    }
}

pub struct FakeServer {
    pub addr: SocketAddr,
    queue: Arc<Mutex<VecDeque<FakeResponse>>>,
    requests: Arc<Mutex<Vec<String>>>,
    captured_requests: Arc<Mutex<Vec<CapturedRequest>>>,
}

impl FakeServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake server");
        let addr = listener.local_addr().expect("local addr");
        let queue: Arc<Mutex<VecDeque<FakeResponse>>> = Arc::new(Mutex::new(VecDeque::new()));
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_requests: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let queue_task = queue.clone();
        let requests_task = requests.clone();
        let captured_requests_task = captured_requests.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                let queue = queue_task.clone();
                let requests = requests_task.clone();
                let captured_requests = captured_requests_task.clone();
                tokio::spawn(async move {
                    if let Some(request) = read_request(&mut socket).await {
                        requests
                            .lock()
                            .await
                            .push(format!("{} {}", request.method, request.path));
                        captured_requests.lock().await.push(request);
                        let resp = queue.lock().await.pop_front().unwrap_or(FakeResponse {
                            status: 500,
                            body: "{\"error\":\"no response queued\"}".to_string(),
                            headers: Vec::new(),
                        });
                        write_response(&mut socket, &resp).await;
                    }
                });
            }
        });
        Self {
            addr,
            queue,
            requests,
            captured_requests,
        }
    }

    pub async fn push(&self, resp: FakeResponse) {
        self.queue.lock().await.push_back(resp);
    }

    pub async fn push_json(&self, status: u16, body: serde_json::Value) {
        self.push(FakeResponse::json(status, body)).await;
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn requests(&self) -> Vec<String> {
        self.requests.lock().await.clone()
    }

    pub async fn captured_requests(&self) -> Vec<CapturedRequest> {
        self.captured_requests.lock().await.clone()
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<CapturedRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_double_crlf(&buf) {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    };
    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut content_length = 0usize;
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }
    let body_start = header_end + 4;
    let mut have = buf.len().saturating_sub(body_start);
    while have < content_length {
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        have = buf.len().saturating_sub(body_start);
    }
    let body = String::from_utf8_lossy(&buf[body_start..]).to_string();
    Some(CapturedRequest {
        method,
        path,
        headers,
        body,
    })
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_response(socket: &mut TcpStream, resp: &FakeResponse) {
    let status_text = match resp.status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let body = resp.body.as_bytes();
    let mut response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        resp.status,
        status_text,
        body.len()
    );
    for (name, value) in &resp.headers {
        response.push_str(name);
        response.push_str(": ");
        response.push_str(value);
        response.push_str("\r\n");
    }
    response.push_str("Connection: close\r\n\r\n");
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.write_all(body).await;
    let _ = socket.shutdown().await;
}

/// A directory under the OS temp dir, removed when dropped.
pub struct TempDir(pub std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn temp_dir(label: &str) -> TempDir {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "gakode-accounts-test-{}-{}-{}",
        std::process::id(),
        label,
        n
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    TempDir(dir)
}

pub fn test_paths(dir: &std::path::Path) -> gakode_core::Paths {
    gakode_core::Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.join("state"),
        runtime_dir: dir.join("runtime"),
    }
}

/// A `tracing::Subscriber` that records every event's fields as text, so a
/// test can assert that a secret never appears in anything logged, even at
/// trace level (`enabled` always returns true).
pub struct CaptureSubscriber {
    buffer: Arc<StdMutex<String>>,
}

impl CaptureSubscriber {
    pub fn new() -> (Self, Arc<StdMutex<String>>) {
        let buffer = Arc::new(StdMutex::new(String::new()));
        (
            Self {
                buffer: buffer.clone(),
            },
            buffer,
        )
    }
}

struct FieldCollector<'a>(&'a mut String);

impl tracing::field::Visit for FieldCollector<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for CaptureSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        event.record(&mut FieldCollector(&mut line));
        let mut buf = self.buffer.lock().unwrap();
        buf.push_str(&line);
        buf.push('\n');
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}
