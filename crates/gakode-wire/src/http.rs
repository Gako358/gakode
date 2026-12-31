use std::time::Duration;

use gakode_contracts::{ModelError, ModelErrorKind};
use gakode_core::Secret;
use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::sse::SseStream;

// Bounds only the time to connect and receive response headers, never the
// lifetime of the SSE body stream that follows. Short under `cargo test` so
// the "server never answers" tests do not slow the suite down.
#[cfg(not(test))]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(test)]
const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);

const MAX_ERROR_DETAIL_CHARS: usize = 500;

#[derive(Clone)]
pub struct Http {
    client: Client,
}

impl Http {
    pub fn new() -> Result<Self, ModelError> {
        let client = Client::builder()
            // A compromised or misconfigured provider must never be able to
            // redirect this client, which would resend provider headers
            // (e.g. api keys) to an arbitrary other host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| network_error(&err))?;
        Ok(Self { client })
    }

    pub async fn post_sse(
        &self,
        url: &str,
        headers: &[(String, Secret)],
        body: &Value,
        cancel: CancellationToken,
    ) -> Result<SseStream, ModelError> {
        let mut request = self.client.post(url).json(body);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.expose());
        }

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled_error()),
            result = tokio::time::timeout(CONNECT_TIMEOUT, request.send()) => match result {
                Ok(Ok(response)) => response,
                Ok(Err(err)) => return Err(network_error(&err)),
                Err(_elapsed) => return Err(connect_timeout_error()),
            },
        };

        let status = response.status();
        let response_headers = response.headers().clone();
        if !status.is_success() {
            let retry_after_ms = retry_after_ms(&response_headers);
            let body_bytes = response.bytes().await.unwrap_or_default();
            return Err(status_error(status, retry_after_ms, &body_bytes));
        }

        Ok(SseStream::new(response, response_headers, cancel))
    }
}

fn retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get("retry-after")?.to_str().ok()?;
    raw.trim().parse::<u64>().ok().map(|secs| secs * 1_000)
}

fn classify_kind(status: StatusCode, error_type: Option<&str>, too_long: bool) -> ModelErrorKind {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        ModelErrorKind::Auth
    } else if status == StatusCode::TOO_MANY_REQUESTS || error_type == Some("rate_limit_error") {
        ModelErrorKind::RateLimited {
            retry_after_ms: None,
        }
    } else if status == StatusCode::PAYLOAD_TOO_LARGE || too_long {
        ModelErrorKind::ContextTooLong
    } else if error_type == Some("overloaded_error") {
        ModelErrorKind::Overloaded
    } else if status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND {
        ModelErrorKind::InvalidRequest
    } else if status.is_server_error() {
        ModelErrorKind::Overloaded
    } else {
        ModelErrorKind::Network
    }
}

fn status_error(status: StatusCode, retry_after_ms: Option<u64>, body: &[u8]) -> ModelError {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let error_type = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/type"))
        .and_then(Value::as_str);
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let too_long = message.to_ascii_lowercase().contains("too long")
        || message.to_ascii_lowercase().contains("maximum context");

    let mut kind = classify_kind(status, error_type, too_long);
    if let ModelErrorKind::RateLimited { .. } = kind {
        kind = ModelErrorKind::RateLimited { retry_after_ms };
    }

    let mut text = format!("provider returned status {}", status.as_u16());
    if kind == ModelErrorKind::InvalidRequest {
        let raw = String::from_utf8_lossy(body);
        let detail = if parsed.is_some() { message } else { &raw };
        let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        if !detail.is_empty() {
            text.push_str(": ");
            text.extend(detail.chars().take(MAX_ERROR_DETAIL_CHARS));
        }
    }

    ModelError {
        kind,
        status: Some(status.as_u16()),
        message: text,
    }
}

pub(crate) fn network_error(err: &reqwest::Error) -> ModelError {
    ModelError {
        kind: ModelErrorKind::Network,
        status: err.status().map(|s| s.as_u16()),
        message: "network error".to_string(),
    }
}

pub(crate) fn cancelled_error() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Cancelled,
        status: None,
        message: "cancelled".to_string(),
    }
}

fn connect_timeout_error() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Network,
        status: None,
        message: "the provider did not respond in time".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures_util::StreamExt;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    fn test_headers() -> Vec<(String, Secret)> {
        vec![(
            "x-api-key".to_string(),
            Secret::new("super-secret".to_string()),
        )]
    }

    async fn drain_request(socket: &mut TcpStream) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length: usize = header_text
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().to_string())
            })
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        while buf.len() - header_end < content_length {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn respond(
        socket: &mut TcpStream,
        status_line: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) {
        let mut head = format!("{status_line}\r\nConnection: close\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(body).await.unwrap();
    }

    fn expect_err(result: Result<SseStream, ModelError>) -> ModelError {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(err) => err,
        }
    }

    #[test]
    fn an_invalid_request_reports_the_providers_reason() {
        let json_body = br#"{"error":{"message":"Invalid schema for function 'x'"}}"#;
        let err = status_error(StatusCode::BAD_REQUEST, None, json_body);
        assert_eq!(
            err.message,
            "provider returned status 400: Invalid schema for function 'x'"
        );

        let err = status_error(StatusCode::BAD_REQUEST, None, b"bad request:\n no model\n");
        assert_eq!(
            err.message,
            "provider returned status 400: bad request: no model"
        );
    }

    #[test]
    fn an_auth_error_never_repeats_the_providers_text() {
        let body = br#"{"error":{"message":"Incorrect API key provided: sk-secret"}}"#;
        let err = status_error(StatusCode::UNAUTHORIZED, None, body);
        assert_eq!(err.message, "provider returned status 401");
    }

    #[tokio::test]
    async fn connect_timeout_fires_when_the_server_never_answers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let http = Http::new().unwrap();
        let err = expect_err(
            http.post_sse(
                &format!("http://{addr}"),
                &test_headers(),
                &json!({}),
                CancellationToken::new(),
            )
            .await,
        );
        assert_eq!(err.kind, ModelErrorKind::Network);
    }

    #[tokio::test]
    async fn sse_stream_cancellation_wakes_even_when_the_server_is_silent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            drain_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let http = Http::new().unwrap();
        let cancel = CancellationToken::new();
        let mut stream = http
            .post_sse(
                &format!("http://{addr}"),
                &test_headers(),
                &json!({}),
                cancel.clone(),
            )
            .await
            .unwrap();

        let cancel_in = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_in.cancel();
        });

        let item = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("the stream hung instead of waking on cancellation")
            .expect("the stream ended instead of reporting cancellation");
        assert_eq!(item.unwrap_err().kind, ModelErrorKind::Cancelled);
    }

    #[tokio::test]
    async fn a_connection_error_is_network() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let http = Http::new().unwrap();
        let err = expect_err(
            http.post_sse(
                &format!("http://{addr}"),
                &test_headers(),
                &json!({}),
                CancellationToken::new(),
            )
            .await,
        );
        assert_eq!(err.kind, ModelErrorKind::Network);
    }

    #[tokio::test]
    async fn a_529_status_is_overloaded() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            drain_request(&mut socket).await;
            respond(&mut socket, "HTTP/1.1 529 Overloaded", &[], b"{}").await;
        });

        let http = Http::new().unwrap();
        let err = expect_err(
            http.post_sse(
                &format!("http://{addr}"),
                &test_headers(),
                &json!({}),
                CancellationToken::new(),
            )
            .await,
        );
        assert_eq!(err.status, Some(529));
        assert_eq!(err.kind, ModelErrorKind::Overloaded);
    }

    #[tokio::test]
    async fn no_redirect_with_credentials_to_another_host() {
        let other_connections = Arc::new(AtomicUsize::new(0));
        let other_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_addr = other_listener.local_addr().unwrap();
        let other_connections_task = other_connections.clone();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = other_listener.accept().await {
                other_connections_task.fetch_add(1, Ordering::SeqCst);
                drain_request(&mut socket).await;
                respond(&mut socket, "HTTP/1.1 200 OK", &[], b"").await;
            }
        });

        let redirecting_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirecting_addr = redirecting_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = redirecting_listener.accept().await.unwrap();
            drain_request(&mut socket).await;
            respond(
                &mut socket,
                "HTTP/1.1 302 Found",
                &[("Location", format!("http://{other_addr}/v1/messages"))],
                b"",
            )
            .await;
        });

        let http = Http::new().unwrap();
        let result = http
            .post_sse(
                &format!("http://{redirecting_addr}"),
                &test_headers(),
                &json!({}),
                CancellationToken::new(),
            )
            .await;

        assert!(result.is_err(), "a redirect must not be followed");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            other_connections.load(Ordering::SeqCst),
            0,
            "the credentials must never reach the redirect target"
        );
    }
}
