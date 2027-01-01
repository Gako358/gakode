#![forbid(unsafe_code)]

use std::io::{Cursor, Read as _, Write as _};

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};

const MAX_STDIN_BYTES: usize = 7 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_ADDRESS_SPACE: u64 = 384 * 1024 * 1024;
// Comfortably below MAX_ADDRESS_SPACE, leaving headroom for the input
// buffers and the output buffer within the same process-wide limit.
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;
const TARGET_WIDTH: u32 = 320;
const TARGET_HEIGHT: u32 = 240;
const BACKGROUND: u16 = 32;

// Matches the Python fixtures' json.dumps(..., validate=True) strictness, except that
// (like the old helper) a non-zero trailing bit in the last symbol is still accepted.
const ENGINE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

#[derive(Deserialize)]
struct Request {
    media_type: String,
    data: String,
}

#[derive(Serialize)]
struct Output {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

fn main() {
    set_address_space_limit();
    // Any unexpected panic while decoding untrusted bytes must still exit 1 with
    // empty stdout, not a different status.
    let output = std::panic::catch_unwind(run).ok().flatten();
    match output {
        Some(bytes) => {
            if std::io::stdout().write_all(&bytes).is_err() {
                std::process::exit(1);
            }
        }
        None => std::process::exit(1),
    }
}

fn set_address_space_limit() {
    let limit = rustix::process::Rlimit {
        current: Some(MAX_ADDRESS_SPACE),
        maximum: Some(MAX_ADDRESS_SPACE),
    };
    if rustix::process::setrlimit(rustix::process::Resource::As, limit).is_err() {
        std::process::exit(1);
    }
}

fn run() -> Option<Vec<u8>> {
    let request_bytes = read_stdin_bounded()?;
    let request: Request = serde_json::from_slice(&request_bytes).ok()?;
    let format = allowed_format(&request.media_type)?;
    let file_bytes = ENGINE.decode(request.data.as_bytes()).ok()?;
    if file_bytes.len() > MAX_FILE_BYTES {
        return None;
    }
    if image::guess_format(&file_bytes).ok()? != format {
        return None;
    }
    let image = decode_image(format, &file_bytes)?;
    let (width, height, rgb) = render(image);
    let bytes = serde_json::to_vec(&Output { width, height, rgb }).ok()?;
    if bytes.len() > MAX_OUTPUT_BYTES {
        return None;
    }
    Some(bytes)
}

fn read_stdin_bounded() -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_STDIN_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_STDIN_BYTES).then_some(buf)
}

fn allowed_format(media_type: &str) -> Option<ImageFormat> {
    match media_type {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::WebP),
        "image/bmp" => Some(ImageFormat::Bmp),
        _ => None,
    }
}

fn check_dimensions(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

fn decode_image(format: ImageFormat, bytes: &[u8]) -> Option<DynamicImage> {
    let mut peek = ImageReader::new(Cursor::new(bytes));
    peek.set_format(format);
    let (width, height) = peek.into_dimensions().ok()?;
    if !check_dimensions(width, height) {
        return None;
    }

    let mut reader = ImageReader::new(Cursor::new(bytes));
    reader.set_format(format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    reader.decode().ok()
}

fn scaled_size(width: u32, height: u32) -> (u32, u32) {
    let scale = (f64::from(TARGET_WIDTH) / f64::from(width)).min(f64::from(TARGET_HEIGHT) / f64::from(height));
    let new_width = round_half_even(f64::from(width) * scale).clamp(1, i64::from(TARGET_WIDTH)) as u32;
    let new_height = round_half_even(f64::from(height) * scale).clamp(1, i64::from(TARGET_HEIGHT)) as u32;
    (new_width, new_height)
}

// The previous Pillow-based helper relied on Python's round(), which breaks ties to
// even; f64::round() breaks ties away from zero, so it is not a drop-in replacement.
fn round_half_even(x: f64) -> i64 {
    let floor = x.floor();
    let diff = x - floor;
    let floor_i = floor as i64;
    match diff.partial_cmp(&0.5) {
        Some(std::cmp::Ordering::Less) => floor_i,
        Some(std::cmp::Ordering::Greater) => floor_i + 1,
        _ => {
            if floor_i % 2 == 0 {
                floor_i
            } else {
                floor_i + 1
            }
        }
    }
}

fn blend(channel: u8, alpha: u8) -> u8 {
    let c = u16::from(channel);
    let a = u16::from(alpha);
    (((c * a) + (BACKGROUND * (255 - a)) + 127) / 255) as u8
}

fn render(image: DynamicImage) -> (u32, u32, Vec<u8>) {
    let has_alpha = image.color().has_alpha();
    let width = image.width();
    let height = image.height();
    let (new_width, new_height) = scaled_size(width, height);
    let resized = (new_width, new_height) != (width, height);

    if has_alpha {
        let rgba = image.into_rgba8();
        let rgba = if resized {
            image::imageops::resize(&rgba, new_width, new_height, image::imageops::FilterType::Lanczos3)
        } else {
            rgba
        };
        let raw = rgba.into_raw();
        let mut out = Vec::with_capacity(raw.len() / 4 * 3);
        for chunk in raw.chunks_exact(4) {
            let alpha = chunk[3];
            out.push(blend(chunk[0], alpha));
            out.push(blend(chunk[1], alpha));
            out.push(blend(chunk[2], alpha));
        }
        (new_width, new_height, out)
    } else {
        let rgb = image.into_rgb8();
        let rgb = if resized {
            image::imageops::resize(&rgb, new_width, new_height, image::imageops::FilterType::Lanczos3)
        } else {
            rgb
        };
        (new_width, new_height, rgb.into_raw())
    }
}
