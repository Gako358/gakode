use std::io::Cursor;
use std::pin::Pin;
use std::task::{Context, Poll};

use gakode_core::{FrameError, MAX_FRAME, read_frame, write_frame};
use serde::{Deserialize, Serialize};
use tokio::io::{self, AsyncWrite};

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Sample {
    value: u32,
}

#[derive(Default)]
struct CountingWriter {
    written: Vec<u8>,
    write_calls: usize,
}

impl AsyncWrite for CountingWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.write_calls += 1;
        this.written.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn write_then_read_round_trips() {
    let mut buf = Vec::new();
    write_frame(&mut buf, &Sample { value: 42 }).await.unwrap();
    let mut cursor = Cursor::new(buf);
    let value: Sample = read_frame(&mut cursor).await.unwrap().unwrap();
    assert_eq!(value, Sample { value: 42 });
}

#[tokio::test]
async fn clean_eof_is_ok_none() {
    let mut cursor = Cursor::new(Vec::<u8>::new());
    let value: Option<Sample> = read_frame(&mut cursor).await.unwrap();
    assert!(value.is_none());
}

#[tokio::test]
async fn eof_inside_header_is_truncated_for_each_position() {
    for header_bytes in 1..4 {
        let mut cursor = Cursor::new(vec![0u8; header_bytes]);
        let err = read_frame::<Sample, _>(&mut cursor).await.unwrap_err();
        assert!(matches!(err, FrameError::Truncated));
    }
}

#[tokio::test]
async fn oversized_frame_is_too_large() {
    let len = (MAX_FRAME + 1) as u32;
    let mut buf = len.to_be_bytes().to_vec();
    buf.extend(std::iter::repeat_n(b'x', 8));
    let mut cursor = Cursor::new(buf);
    let err = read_frame::<Sample, _>(&mut cursor).await.unwrap_err();
    assert!(matches!(err, FrameError::TooLarge(n) if n == len as usize));
}

#[tokio::test]
async fn cut_frame_is_truncated() {
    let body = serde_json::to_vec(&Sample { value: 1 }).unwrap();
    let mut buf = (body.len() as u32).to_be_bytes().to_vec();
    buf.extend_from_slice(&body[..body.len() - 1]);
    let mut cursor = Cursor::new(buf);
    let err = read_frame::<Sample, _>(&mut cursor).await.unwrap_err();
    assert!(matches!(err, FrameError::Truncated));
}

#[tokio::test]
async fn write_frame_writes_once() {
    let mut writer = CountingWriter::default();
    write_frame(&mut writer, &Sample { value: 7 })
        .await
        .unwrap();
    assert_eq!(writer.write_calls, 1);

    let mut cursor = Cursor::new(writer.written);
    let value: Sample = read_frame(&mut cursor).await.unwrap().unwrap();
    assert_eq!(value, Sample { value: 7 });
}

#[tokio::test]
async fn oversized_body_writes_nothing() {
    #[derive(Serialize)]
    struct Big {
        value: String,
    }
    let big = Big {
        value: "x".repeat(MAX_FRAME + 1),
    };
    let mut writer = CountingWriter::default();
    let err = write_frame(&mut writer, &big).await.unwrap_err();
    assert!(matches!(err, FrameError::TooLarge(n) if n > MAX_FRAME));
    assert_eq!(writer.write_calls, 0);
    assert!(writer.written.is_empty());
}
