use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_util::{Stream, StreamExt};
use gakode_contracts::{ModelError, ModelErrorKind};
use reqwest::Response;
use reqwest::header::HeaderMap;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::http::{cancelled_error, network_error};

/// A single SSE line is normally a small JSON fragment; this bounds memory use
/// if a server never sends a line terminator.
const MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

pub struct SseStream {
    inner: Pin<Box<dyn Stream<Item = Result<Vec<u8>, ModelError>> + Send>>,
    headers: HeaderMap,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
    decoder: SseDecoder,
    pending: VecDeque<SseEvent>,
    pending_error: Option<ModelError>,
    done: bool,
}

impl SseStream {
    pub(crate) fn new(response: Response, headers: HeaderMap, cancel: CancellationToken) -> Self {
        let inner = response.bytes_stream().map(|item| {
            item.map(|bytes| bytes.to_vec())
                .map_err(|err| network_error(&err))
        });
        Self {
            inner: Box::pin(inner),
            headers,
            cancelled: Box::pin(cancel.cancelled_owned()),
            decoder: SseDecoder::new(),
            pending: VecDeque::new(),
            pending_error: None,
            done: false,
        }
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }
}

impl Stream for SseStream {
    type Item = Result<SseEvent, ModelError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if this.done {
                return Poll::Ready(None);
            }
            // Polling (rather than only checking is_cancelled()) registers this
            // task's waker with the token, so a silent server no longer hangs
            // the stream after cancellation: the token wakes us directly.
            if this.cancelled.as_mut().poll(cx).is_ready() {
                this.done = true;
                return Poll::Ready(Some(Err(cancelled_error())));
            }
            if let Some(event) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }
            if let Some(err) = this.pending_error.take() {
                this.done = true;
                return Poll::Ready(Some(Err(err)));
            }
            match this.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if let Err(err) = this.decoder.feed(&chunk, &mut this.pending) {
                        this.pending_error = Some(err);
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => this.done = true,
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

fn line_too_long_error() -> ModelError {
    ModelError {
        kind: ModelErrorKind::Network,
        status: None,
        message: "a line in the event stream had no terminator within the size limit".to_string(),
    }
}

struct SseDecoder {
    buf: Vec<u8>,
    event: Option<String>,
    data_lines: Vec<String>,
}

impl SseDecoder {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            event: None,
            data_lines: Vec::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8], out: &mut VecDeque<SseEvent>) -> Result<(), ModelError> {
        self.buf.extend_from_slice(bytes);
        while let Some(line) = self.take_line() {
            self.process_line(&line, out);
        }
        if self.buf.len() > MAX_LINE_BYTES {
            return Err(line_too_long_error());
        }
        Ok(())
    }

    fn take_line(&mut self) -> Option<Vec<u8>> {
        let idx = self.buf.iter().position(|&b| b == b'\n' || b == b'\r')?;
        let line: Vec<u8> = self.buf.drain(..idx).collect();
        let terminator = self.buf.remove(0);
        if terminator == b'\r' && self.buf.first() == Some(&b'\n') {
            self.buf.remove(0);
        }
        Some(line)
    }

    fn process_line(&mut self, line: &[u8], out: &mut VecDeque<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        let line = String::from_utf8_lossy(line);
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(idx) => {
                let field = &line[..idx];
                let rest = &line[idx + 1..];
                (field, rest.strip_prefix(' ').unwrap_or(rest))
            }
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data_lines.push(value.to_string()),
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut VecDeque<SseEvent>) {
        if self.event.is_none() && self.data_lines.is_empty() {
            return;
        }
        out.push_back(SseEvent {
            event: self.event.take(),
            data: self.data_lines.join("\n"),
        });
        self.data_lines.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_all(bytes: &[u8]) -> Vec<SseEvent> {
        let mut decoder = SseDecoder::new();
        let mut out = VecDeque::new();
        decoder.feed(bytes, &mut out).unwrap();
        out.into_iter().collect()
    }

    #[test]
    fn split_at_every_byte_position_gives_the_same_events() {
        let payload = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

        let whole = decode_all(payload);
        assert_eq!(whole.len(), 3);

        for split in 0..=payload.len() {
            let mut decoder = SseDecoder::new();
            let mut out = VecDeque::new();
            decoder.feed(&payload[..split], &mut out).unwrap();
            decoder.feed(&payload[split..], &mut out).unwrap();
            let events: Vec<SseEvent> = out.into_iter().collect();
            assert_eq!(events, whole, "mismatch when split at byte {split}");
        }
    }

    #[test]
    fn byte_by_byte_feed_gives_the_same_events() {
        let payload = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n";
        let whole = decode_all(payload);

        let mut decoder = SseDecoder::new();
        let mut out = VecDeque::new();
        for byte in payload {
            decoder.feed(std::slice::from_ref(byte), &mut out).unwrap();
        }
        let events: Vec<SseEvent> = out.into_iter().collect();
        assert_eq!(events, whole);
    }

    #[test]
    fn a_line_without_a_terminator_has_a_size_limit() {
        let mut decoder = SseDecoder::new();
        let mut out = VecDeque::new();
        let chunk = vec![b'a'; MAX_LINE_BYTES / 4];
        let mut result = Ok(());
        for _ in 0..6 {
            result = decoder.feed(&chunk, &mut out);
            if result.is_err() {
                break;
            }
        }
        let err = result.unwrap_err();
        assert_eq!(err.kind, ModelErrorKind::Network);
        assert!(out.is_empty());
    }

    #[test]
    fn multi_line_data_is_joined_with_newline() {
        let payload = b"data: line one\ndata: line two\n\n";
        let events = decode_all(payload);
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "line one\nline two".to_string()
            }]
        );
    }

    #[test]
    fn comment_lines_are_ignored() {
        let payload = b": keep-alive\ndata: ok\n\n";
        let events = decode_all(payload);
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "ok".to_string()
            }]
        );
    }
}
