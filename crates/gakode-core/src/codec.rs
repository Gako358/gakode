use std::io;

use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("frame of {0} bytes exceeds the {MAX_FRAME} byte maximum")]
    TooLarge(usize),
    #[error("invalid frame json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("frame truncated")]
    Truncated,
}

/// Reads one length-prefixed JSON frame. A clean EOF before any byte of the next frame
/// is `Ok(None)`; an EOF partway through a frame is `Truncated`. Not cancel-safe: run it
/// in its own task, never inside `select!`.
pub async fn read_frame<T, R>(r: &mut R) -> Result<Option<T>, FrameError>
where
    T: DeserializeOwned,
    R: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    let mut read = 0;
    while read < len_buf.len() {
        match r.read(&mut len_buf[read..]).await {
            Ok(0) if read == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => read += n,
            Err(e) => return Err(FrameError::Io(e)),
        }
    }

    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }

    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await.map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => FrameError::Truncated,
        _ => FrameError::Io(e),
    })?;

    Ok(Some(serde_json::from_slice(&body)?))
}

pub async fn write_frame<T, W>(w: &mut W, v: &T) -> Result<(), FrameError>
where
    T: Serialize,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 4];
    serde_json::to_writer(&mut buf, v)?;
    let body_len = buf.len() - 4;
    if body_len > MAX_FRAME {
        return Err(FrameError::TooLarge(body_len));
    }
    buf[..4].copy_from_slice(&(body_len as u32).to_be_bytes());

    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}
