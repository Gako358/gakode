use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use gakode_contracts::{
    Initiator, Message, ModelClient, ModelError, ModelErrorKind, ModelEvent, ModelRequest, Part,
    Prepared, RequestAuth, Role, StopReason, ToolContent, ToolResult, ToolSpec, ToolStatus,
};
use gakode_core::{CallId, Secret};
use gakode_wire::AnthropicMessages;
use gakode_wire::http::Http;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

struct FakeAuth {
    base_url: String,
    invalidated: Arc<AtomicUsize>,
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
            headers: vec![("x-api-key".to_string(), Secret::new("test-key".to_string()))],
        })
    }

    async fn invalidate(&self) {
        self.invalidated.fetch_add(1, Ordering::SeqCst);
    }
}

fn build_request() -> ModelRequest {
    ModelRequest {
        model: "claude-test".to_string(),
        system: Arc::from("be helpful"),
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: "hi".to_string(),
            }],
        }],
        tools: Arc::from(Vec::<ToolSpec>::new()),
        max_output_tokens: 1024,
        effort: None,
        extra: Map::new(),
        cache_key: "chat-1".to_string(),
        initiator: Initiator::User,
    }
}

fn sse_body(events: &[(&str, Value)]) -> Vec<u8> {
    let mut out = String::new();
    for (event, data) in events {
        out.push_str(&format!("event: {event}\ndata: {data}\n\n"));
    }
    out.into_bytes()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn read_request(socket: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await.unwrap();
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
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
    buf.split_off(header_end)
}

async fn write_response(
    socket: &mut TcpStream,
    status_line: &str,
    headers: &[(&str, String)],
    chunks: &[Vec<u8>],
) {
    let mut head = format!("{status_line}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    socket.write_all(head.as_bytes()).await.unwrap();
    for piece in chunks {
        socket.write_all(piece).await.unwrap();
        let _ = socket.flush().await;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn serve_once(
    listener: TcpListener,
    status_line: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
) {
    let (mut socket, _) = listener.accept().await.unwrap();
    read_request(&mut socket).await;
    write_response(&mut socket, status_line, &headers, &[body]).await;
}

fn text_stream_body() -> Vec<u8> {
    sse_body(&[
        (
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":4,"cache_creation_input_tokens":0,"output_tokens":0}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":", world"}}),
        ),
        (
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ])
}

async fn collect(
    stream: &mut gakode_contracts::ModelStream,
) -> Vec<Result<ModelEvent, ModelError>> {
    let mut out = Vec::new();
    while let Some(item) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
    {
        out.push(item);
    }
    out
}

async fn request_body_for(req: ModelRequest) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = read_request(&mut socket).await;
        write_response(&mut socket, "HTTP/1.1 200 OK", &[], &[text_stream_body()]).await;
        let _ = tx.send(body);
    });

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client.stream(req, CancellationToken::new()).await.unwrap();
    let _ = collect(&mut stream).await;

    let raw = rx.await.unwrap();
    serde_json::from_slice(&raw).unwrap()
}

#[tokio::test]
async fn text_stream_reports_text_and_usage() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(
        listener,
        "HTTP/1.1 200 OK",
        vec![],
        text_stream_body(),
    ));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    let texts: Vec<&str> = events
        .iter()
        .filter_map(|e| {
            if let Ok(ModelEvent::TextDelta { text, .. }) = e {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(texts, vec!["Hello", ", world"]);

    let usage = events
        .iter()
        .find_map(|e| {
            if let Ok(ModelEvent::Usage { usage }) = e {
                Some(usage)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(usage.input, 10);
    assert_eq!(usage.cache_read, 4);
    assert_eq!(usage.output, 5);

    let stop = events
        .iter()
        .find_map(|e| {
            if let Ok(ModelEvent::Stop { reason }) = e {
                Some(reason)
            } else {
                None
            }
        })
        .unwrap();
    assert!(matches!(stop, StopReason::EndTurn));
}

#[tokio::test]
async fn parallel_tool_calls_resolve_their_own_arguments() {
    let body = sse_body(&[
        (
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":8}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file"}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_2","name":"grep"}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"q\":\"fo"}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"a.rs\"}"}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"o\"}"}}),
        ),
        (
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
        (
            "content_block_stop",
            json!({"type":"content_block_stop","index":1}),
        ),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(listener, "HTTP/1.1 200 OK", vec![], body));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    let mut calls: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let Ok(ModelEvent::PartDone {
                part: Part::ToolCall { call },
                ..
            }) = e
            {
                Some(call)
            } else {
                None
            }
        })
        .collect();
    calls.sort_by(|a, b| a.name.cmp(&b.name));

    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "grep");
    assert_eq!(calls[0].provider_id, "toolu_2");
    assert_eq!(calls[0].args, json!({"q": "foo"}));
    assert!(calls[0].id.as_str().starts_with("t-"));
    assert_eq!(calls[1].name, "read_file");
    assert_eq!(calls[1].provider_id, "toolu_1");
    assert_eq!(calls[1].args, json!({"path": "a.rs"}));
}

#[tokio::test]
async fn thinking_block_carries_a_signature() {
    let body = sse_body(&[
        (
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think"}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-abc"}}),
        ),
        (
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(listener, "HTTP/1.1 200 OK", vec![], body));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    let reasoning = events
        .iter()
        .find_map(|e| {
            if let Ok(ModelEvent::PartDone {
                part: Part::Reasoning { text, opaque },
                ..
            }) = e
            {
                Some((text, opaque))
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(reasoning.0, "Let me think");
    let opaque = reasoning.1.as_ref().unwrap();
    assert_eq!(opaque.provider, "anthropic");
    assert_eq!(opaque.model, "claude-test");
    assert_eq!(
        opaque.data.get("signature").and_then(Value::as_str),
        Some("sig-abc")
    );
}

#[tokio::test]
async fn mid_stream_error_event_ends_the_stream() {
    let body = sse_body(&[
        (
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
        ),
        (
            "error",
            json!({"type":"error","error":{"type":"overloaded_error","message":"the server is overloaded"}}),
        ),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(listener, "HTTP/1.1 200 OK", vec![], body));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    // The error arrives after a real event, not as the very first one: the
    // partial text already streamed must still reach the caller.
    assert!(events.len() >= 2, "expected progress before the error");
    assert!(matches!(events[0], Ok(ModelEvent::TextDelta { .. })));

    let last = events.last().unwrap();
    let err = last.as_ref().unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::Overloaded);
    assert!(!err.message.contains("overloaded_error"));
    assert!(
        !err.message
            .to_ascii_lowercase()
            .contains("the server is overloaded")
    );
}

#[tokio::test]
async fn a_stream_cut_before_its_stop_event_is_truncated() {
    let body = sse_body(&[
        (
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":5}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
        ),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(listener, "HTTP/1.1 200 OK", vec![], body));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    let last = events.last().unwrap();
    assert_eq!(last.as_ref().unwrap_err().kind, ModelErrorKind::Truncated);
}

#[tokio::test]
async fn a_401_is_retried_once_after_invalidating_auth() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let success_body = text_stream_body();
    tokio::spawn(async move {
        {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            write_response(
                &mut socket,
                "HTTP/1.1 401 Unauthorized",
                &[],
                &[br#"{"type":"error","error":{"type":"authentication_error","message":"invalid key"}}"#.to_vec()],
            )
            .await;
        }
        {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            write_response(&mut socket, "HTTP/1.1 200 OK", &[], &[success_body]).await;
        }
    });

    let invalidated = Arc::new(AtomicUsize::new(0));
    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: invalidated.clone(),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    assert_eq!(invalidated.load(Ordering::SeqCst), 1);
    assert!(events.iter().any(|e| matches!(
        e,
        Ok(ModelEvent::Stop {
            reason: StopReason::EndTurn
        })
    )));
}

#[tokio::test]
async fn a_429_reports_retry_after_in_milliseconds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(
        listener,
        "HTTP/1.1 429 Too Many Requests",
        vec![("retry-after", "2".to_string())],
        br#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#.to_vec(),
    ));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let err = match client
        .stream(build_request(), CancellationToken::new())
        .await
    {
        Ok(_) => panic!("expected the 429 status to be reported as an error"),
        Err(err) => err,
    };

    assert_eq!(err.status, Some(429));
    assert_eq!(
        err.kind,
        ModelErrorKind::RateLimited {
            retry_after_ms: Some(2_000)
        }
    );
    assert!(!err.message.contains("slow down"));
}

#[tokio::test]
async fn a_prompt_too_long_is_reported_without_echoing_the_body() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = br#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#.to_vec();
    tokio::spawn(serve_once(
        listener,
        "HTTP/1.1 400 Bad Request",
        vec![],
        body,
    ));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let err = match client
        .stream(build_request(), CancellationToken::new())
        .await
    {
        Ok(_) => panic!("expected the 400 status to be reported as an error"),
        Err(err) => err,
    };

    assert_eq!(err.status, Some(400));
    assert_eq!(err.kind, ModelErrorKind::ContextTooLong);
    assert!(!err.message.contains("250000"));
    assert!(!err.message.contains("maximum"));
}

#[tokio::test]
async fn the_request_body_carries_cache_control_breakpoints() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = read_request(&mut socket).await;
        write_response(&mut socket, "HTTP/1.1 200 OK", &[], &[text_stream_body()]).await;
        let _ = tx.send(body);
    });

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let _ = collect(&mut stream).await;

    let raw = rx.await.unwrap();
    let body: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(body["model"], json!("claude-test"));
    assert_eq!(
        body["system"][0]["cache_control"]["type"],
        json!("ephemeral")
    );
    let messages = body["messages"].as_array().unwrap();
    let last_user_content = messages.last().unwrap()["content"].as_array().unwrap();
    assert_eq!(
        last_user_content.last().unwrap()["cache_control"]["type"],
        json!("ephemeral")
    );
}

fn user_text(text: &str) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: text.to_string(),
        }],
    }
}

fn assistant_text(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        parts: vec![Part::Text {
            text: text.to_string(),
        }],
    }
}

#[tokio::test]
async fn anthropic_ratelimit_headers_become_rate_limit_events() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(
        listener,
        "HTTP/1.1 200 OK",
        vec![
            ("anthropic-ratelimit-tokens-remaining", "100".to_string()),
            ("anthropic-ratelimit-tokens-limit", "1000".to_string()),
            ("anthropic-ratelimit-tokens-reset", "1700000000".to_string()),
        ],
        text_stream_body(),
    ));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    let limit = events
        .iter()
        .find_map(|e| {
            if let Ok(ModelEvent::RateLimit { limit }) = e {
                Some(limit)
            } else {
                None
            }
        })
        .expect("expected a RateLimit event from the ratelimit headers");
    assert_eq!(limit.label, "tokens");
    assert_eq!(limit.used_percent, Some(90.0));
    assert_eq!(limit.resets_at, Some(1_700_000_000_000));
}

#[tokio::test]
async fn usage_output_comes_from_message_delta_not_message_start() {
    let body = sse_body(&[
        (
            "message_start",
            json!({"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":99}}}),
        ),
        (
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        (
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
        ),
        (
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
        (
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}),
        ),
        ("message_stop", json!({"type":"message_stop"})),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_once(listener, "HTTP/1.1 200 OK", vec![], body));

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let mut stream = client
        .stream(build_request(), CancellationToken::new())
        .await
        .unwrap();
    let events = collect(&mut stream).await;

    let usage = events
        .iter()
        .find_map(|e| {
            if let Ok(ModelEvent::Usage { usage }) = e {
                Some(usage)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(usage.output, 7, "message_delta's count must win");
}

#[tokio::test]
async fn extra_is_merged_into_the_body_last() {
    let mut req = build_request();
    req.extra.insert("max_tokens".to_string(), json!(42));
    req.extra
        .insert("metadata".to_string(), json!({"user_id": "abc"}));

    let body = request_body_for(req).await;
    assert_eq!(body["max_tokens"], json!(42));
    assert_eq!(body["metadata"]["user_id"], json!("abc"));
}

#[tokio::test]
async fn effort_maps_to_thinking_and_output_config() {
    let mut req = build_request();
    req.effort = Some("high".to_string());

    let body = request_body_for(req).await;
    assert_eq!(body["thinking"]["type"], json!("adaptive"));
    assert_eq!(body["output_config"]["effort"], json!("high"));
}

#[tokio::test]
async fn a_second_401_fails() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            write_response(
                &mut socket,
                "HTTP/1.1 401 Unauthorized",
                &[],
                &[br#"{"type":"error","error":{"type":"authentication_error","message":"invalid key"}}"#.to_vec()],
            )
            .await;
        }
    });

    let invalidated = Arc::new(AtomicUsize::new(0));
    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: invalidated.clone(),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let err = match client
        .stream(build_request(), CancellationToken::new())
        .await
    {
        Ok(_) => panic!("a second 401 must fail, not retry forever"),
        Err(err) => err,
    };

    assert_eq!(err.status, Some(401));
    assert_eq!(err.kind, ModelErrorKind::Auth);
    assert_eq!(
        invalidated.load(Ordering::SeqCst),
        1,
        "invalidate must run once, not once per attempt"
    );
}

#[tokio::test]
async fn images_in_request_and_tool_result_are_base64_blocks() {
    let mut req = build_request();
    req.messages = vec![
        Message {
            role: Role::User,
            parts: vec![
                Part::Text {
                    text: "look at this".to_string(),
                },
                Part::Image {
                    media_type: "image/png".to_string(),
                    data: "abc123".to_string(),
                },
            ],
        },
        assistant_text("one moment"),
        Message {
            role: Role::User,
            parts: vec![Part::ToolOutput {
                call_id: CallId::new(),
                provider_id: "toolu_9".to_string(),
                result: ToolResult {
                    status: ToolStatus::Ok,
                    content: vec![ToolContent::Image {
                        media_type: "image/jpeg".to_string(),
                        data: "xyz789".to_string(),
                    }],
                    display: None,
                },
            }],
        },
    ];

    let body = request_body_for(req).await;
    let messages = body["messages"].as_array().unwrap();

    let first_content = messages[0]["content"].as_array().unwrap();
    let image_block = first_content
        .iter()
        .find(|b| b["type"] == json!("image"))
        .expect("expected an image block in the user message");
    assert_eq!(image_block["source"]["media_type"], json!("image/png"));
    assert_eq!(image_block["source"]["data"], json!("abc123"));
    assert_eq!(image_block["source"]["type"], json!("base64"));

    let tool_result_content = messages[2]["content"][0]["content"].as_array().unwrap();
    let result_image = &tool_result_content[0];
    assert_eq!(result_image["type"], json!("image"));
    assert_eq!(result_image["source"]["media_type"], json!("image/jpeg"));
    assert_eq!(result_image["source"]["data"], json!("xyz789"));
}

#[tokio::test]
async fn tool_output_error_status_sets_is_error() {
    let mut req = build_request();
    req.messages = vec![
        assistant_text("calling a tool"),
        Message {
            role: Role::User,
            parts: vec![
                Part::ToolOutput {
                    call_id: CallId::new(),
                    provider_id: "toolu_ok".to_string(),
                    result: ToolResult::text("done"),
                },
                Part::ToolOutput {
                    call_id: CallId::new(),
                    provider_id: "toolu_err".to_string(),
                    result: ToolResult::error("boom"),
                },
            ],
        },
    ];

    let body = request_body_for(req).await;
    let content = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(content[0]["tool_use_id"], json!("toolu_ok"));
    assert_eq!(content[0]["is_error"], json!(false));
    assert_eq!(content[1]["tool_use_id"], json!("toolu_err"));
    assert_eq!(content[1]["is_error"], json!(true));
}

#[tokio::test]
async fn empty_text_parts_are_omitted() {
    let mut req = build_request();
    req.messages = vec![Message {
        role: Role::User,
        parts: vec![
            Part::Text {
                text: String::new(),
            },
            Part::Text {
                text: "real content".to_string(),
            },
        ],
    }];

    let body = request_body_for(req).await;
    let content = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "the empty text block must be dropped");
    assert_eq!(content[0]["text"], json!("real content"));
}

#[tokio::test]
async fn cache_control_breakpoints_cover_the_last_tool_and_last_two_user_messages() {
    let mut req = build_request();
    req.messages = vec![
        user_text("first"),
        assistant_text("ack one"),
        user_text("second"),
        assistant_text("ack two"),
        user_text("third"),
    ];
    req.tools = Arc::from(vec![
        ToolSpec {
            name: "alpha".to_string(),
            description: "first tool".to_string(),
            input_schema: json!({}),
        },
        ToolSpec {
            name: "beta".to_string(),
            description: "second tool".to_string(),
            input_schema: json!({}),
        },
    ]);

    let body = request_body_for(req).await;

    let tools = body["tools"].as_array().unwrap();
    assert!(tools[0].get("cache_control").is_none());
    assert_eq!(tools[1]["cache_control"]["type"], json!("ephemeral"));

    let messages = body["messages"].as_array().unwrap();
    // index 0 ("first") must not be tagged: only the last two user messages are.
    let first_user_content = messages[0]["content"].as_array().unwrap();
    assert!(first_user_content[0].get("cache_control").is_none());
    let second_user_content = messages[2]["content"].as_array().unwrap();
    assert_eq!(
        second_user_content[0]["cache_control"]["type"],
        json!("ephemeral")
    );
    let third_user_content = messages[4]["content"].as_array().unwrap();
    assert_eq!(
        third_user_content[0]["cache_control"]["type"],
        json!("ephemeral")
    );
}

#[tokio::test]
async fn anthropic_messages_cancellation_wakes_even_when_the_server_is_silent() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let auth = Arc::new(FakeAuth {
        base_url: format!("http://{addr}"),
        invalidated: Arc::new(AtomicUsize::new(0)),
    });
    let client = AnthropicMessages::new(Http::new().unwrap(), "anthropic".to_string(), auth);
    let cancel = CancellationToken::new();
    let mut stream = client
        .stream(build_request(), cancel.clone())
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
