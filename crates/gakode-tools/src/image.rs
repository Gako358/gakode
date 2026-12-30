use std::path::Path;

use base64::Engine as _;
use gakode_contracts::{ToolContent, ToolResult, ToolStatus};
use serde::Deserialize;
use serde_json::Value;

use crate::guard::Guard;

#[derive(Deserialize)]
struct ImageArgs {
    path: String,
}

/// Detects the media type from the file's own magic bytes, not its extension: a file named
/// `x.png` that is not actually a PNG is rejected rather than trusted.
fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

pub fn view_image(guard: &Guard, confine: bool, args: &Value) -> ToolResult {
    let a: ImageArgs = match serde_json::from_value(args.clone()) {
        Ok(v) => v,
        Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
    };
    let path = Path::new(&a.path);
    let bytes = if confine {
        match guard.read_bytes(path) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(format!("{}: {e}", a.path)),
        }
    } else {
        match std::fs::read(guard.resolve(path)) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(format!("{}: {e}", a.path)),
        }
    };
    let Some(media_type) = detect_media_type(&bytes) else {
        return ToolResult::error(format!(
            "{}: not an image file (png, jpg, jpeg, gif, webp)",
            a.path
        ));
    };
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    ToolResult {
        status: ToolStatus::Ok,
        content: vec![ToolContent::Image {
            media_type: media_type.to_string(),
            data,
        }],
        display: None,
    }
}
