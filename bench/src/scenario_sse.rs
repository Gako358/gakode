use std::time::Instant;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::harness::{Measurement, ns};

const EVENTS: usize = 2_000;

fn sse_body() -> String {
    let mut body = String::new();
    for i in 0..EVENTS {
        body.push_str("event: content_block_delta\ndata: ");
        body.push_str(
            &serde_json::json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": format!("chunk {i} of streamed text")}
            })
            .to_string(),
        );
        body.push_str("\n\n");
    }
    body
}

async fn drain_request(socket: &mut tokio::net::TcpStream) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            return;
        }
    }
}

/// `Http::post_sse` (gakode-wire) against a local TCP server streaming a batch of small
/// `content_block_delta` events, decoded through the real `SseStream`.
pub fn run(runtime: &tokio::runtime::Runtime) -> Measurement {
    let elapsed = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let body = sse_body();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            drain_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });

        let http = gakode_wire::http::Http::new().expect("build http client");
        let start = Instant::now();
        let mut stream = http
            .post_sse(
                &format!("http://{addr}"),
                &[],
                &serde_json::json!({}),
                CancellationToken::new(),
            )
            .await
            .expect("post_sse");
        let mut count = 0usize;
        while let Some(event) = stream.next().await {
            std::hint::black_box(event.expect("sse event"));
            count += 1;
        }
        assert_eq!(count, EVENTS, "must decode every streamed event");
        start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    });
    ns(elapsed)
}
