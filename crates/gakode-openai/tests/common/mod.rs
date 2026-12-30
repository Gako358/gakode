use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gakode_contracts::{Initiator, ModelError, Prepared, RequestAuth};
use gakode_core::Secret;
use tokio_util::sync::CancellationToken;

pub struct FixtureResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl FixtureResponse {
    pub fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "text/event-stream".into())],
            body: body.into(),
        }
    }

    pub fn error(
        status: u16,
        reason: &'static str,
        body: impl Into<String>,
        extra: Vec<(&str, &str)>,
    ) -> Self {
        let mut headers = vec![("Content-Type".into(), "application/json".into())];
        headers.extend(
            extra
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        Self {
            status,
            reason,
            headers,
            body: body.into(),
        }
    }
}

/// Headers of one received request, as (lowercased name, trimmed value).
pub type CapturedHeaders = Vec<(String, String)>;

/// Serves each response in order on its own connection, then closes it.
/// Good enough for the fixed, short request/response pairs used by these tests.
/// Returns the base URL and the headers of every request received, in order.
pub fn spawn_server(responses: Vec<FixtureResponse>) -> (String, Arc<Mutex<Vec<CapturedHeaders>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
    let addr = listener.local_addr().expect("local addr");
    let captured: Arc<Mutex<Vec<CapturedHeaders>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_writer = captured.clone();
    std::thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let headers = read_request(&mut stream);
            captured_writer.lock().unwrap().push(headers);
            let mut out = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
            for (key, value) in &response.headers {
                out.push_str(&format!("{key}: {value}\r\n"));
            }
            out.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                response.body.len()
            ));
            out.push_str(&response.body);
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), captured)
}

fn read_request(stream: &mut std::net::TcpStream) -> CapturedHeaders {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return Vec::new();
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(pos) = find_header_end(&data) {
            break pos;
        }
    };
    let header_text = String::from_utf8_lossy(&data[..header_end]).to_string();
    let headers: CapturedHeaders = header_text
        .split("\r\n")
        .skip(1) // the request line (e.g. "POST /path HTTP/1.1")
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    let content_length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body_len = data.len() - (header_end + 4);
    while body_len < content_length {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        body_len += n;
    }
    headers
}

fn find_header_end(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n")
}

/// What one connection does, for the cancellation tests: answer normally, or
/// hang (reading the request but never writing a reply, or writing only the
/// response headers and then never writing a body). Long enough that any
/// correct cancellation returns well before it, short enough to not stall
/// the test binary's own exit.
const HANG_DURATION: Duration = Duration::from_secs(5);

pub enum Action {
    Respond(FixtureResponse),
    HangBeforeHeaders,
    HangAfterHeaders,
}

/// Like [`spawn_server`], but a connection can hang instead of answering, to
/// prove that cancellation ends the request without waiting for the server.
pub fn spawn_server_with_hangs(actions: Vec<Action>) -> (String, Arc<Mutex<Vec<CapturedHeaders>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
    let addr = listener.local_addr().expect("local addr");
    let captured: Arc<Mutex<Vec<CapturedHeaders>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_writer = captured.clone();
    std::thread::spawn(move || {
        for action in actions {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let headers = read_request(&mut stream);
            captured_writer.lock().unwrap().push(headers);
            match action {
                Action::Respond(response) => {
                    let mut out = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
                    for (key, value) in &response.headers {
                        out.push_str(&format!("{key}: {value}\r\n"));
                    }
                    out.push_str(&format!(
                        "Content-Length: {}\r\nConnection: close\r\n\r\n",
                        response.body.len()
                    ));
                    out.push_str(&response.body);
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                }
                Action::HangBeforeHeaders => {
                    std::thread::sleep(HANG_DURATION);
                }
                Action::HangAfterHeaders => {
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
                    let _ = stream.flush();
                    std::thread::sleep(HANG_DURATION);
                }
            }
        }
    });
    (format!("http://{addr}"), captured)
}

/// A `RequestAuth` whose `invalidate` cancels `cancel`, to deterministically
/// place a cancellation exactly between a 401 and the retry it triggers.
pub struct CancelOnInvalidateAuth {
    base_url: String,
    cancel: CancellationToken,
}

impl CancelOnInvalidateAuth {
    pub fn new(base_url: String, cancel: CancellationToken) -> Arc<Self> {
        Arc::new(Self { base_url, cancel })
    }
}

#[async_trait]
impl RequestAuth for CancelOnInvalidateAuth {
    async fn prepare(
        &self,
        _initiator: Initiator,
        _has_images: bool,
    ) -> Result<Prepared, ModelError> {
        Ok(Prepared {
            base_url: self.base_url.clone(),
            headers: vec![("authorization".to_string(), Secret::new("token".into()))],
        })
    }

    async fn invalidate(&self) {
        self.cancel.cancel();
    }
}

pub struct FakeAuth {
    base_url: String,
    headers: Vec<(String, String)>,
    invalidated: AtomicU32,
}

impl FakeAuth {
    /// Returns only an `authorization` header from `prepare`, like a plain API key.
    pub fn new(base_url: String) -> Arc<Self> {
        Self::with_headers(base_url, vec![("authorization".into(), "token".into())])
    }

    /// Returns exactly `headers` from `prepare`, e.g. to mimic Copilot's own
    /// `x-initiator` header alongside `authorization`.
    pub fn with_headers(base_url: String, headers: Vec<(String, String)>) -> Arc<Self> {
        Arc::new(Self {
            base_url,
            headers,
            invalidated: AtomicU32::new(0),
        })
    }

    pub fn invalidated_count(&self) -> u32 {
        self.invalidated.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl RequestAuth for FakeAuth {
    async fn prepare(
        &self,
        _initiator: Initiator,
        _has_images: bool,
    ) -> Result<Prepared, ModelError> {
        Ok(Prepared {
            base_url: self.base_url.clone(),
            headers: self
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), Secret::new(v.clone())))
                .collect(),
        })
    }

    async fn invalidate(&self) {
        self.invalidated.fetch_add(1, Ordering::SeqCst);
    }
}
