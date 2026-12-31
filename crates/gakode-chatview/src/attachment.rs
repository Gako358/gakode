use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use gakode_contracts::Part;

const IMAGE_EXTENSIONS: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("bmp", "image/bmp"),
];

pub fn image_media_type(path: &str) -> Option<&'static str> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    IMAGE_EXTENSIONS
        .iter()
        .find(|(known, _)| *known == ext)
        .map(|(_, media_type)| *media_type)
}

/// Label stored in `PendingImage::path` for a clipboard capture: display-only, never a real
/// filesystem path and never reopened as a file.
pub const CLIPBOARD_LABEL: &str = "(clipboard)";

#[derive(Clone, Debug, PartialEq)]
pub enum PendingImageState {
    Loading,
    Ready { image: Part, raster: Option<Raster> },
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingImage {
    pub path: String,
    pub media_type: &'static str,
    pub state: PendingImageState,
}

impl PendingImage {
    /// Sanitized, single-line text for the prompt chip; the one place a pending image's path
    /// or error text is shown, so control characters and raw error payloads never reach the
    /// terminal unfiltered.
    pub fn chip_label(&self) -> String {
        let shown = gakode_core::sanitize(&self.path).replace(['\n', '\t'], " ");
        match &self.state {
            PendingImageState::Loading => format!("loading {shown}"),
            PendingImageState::Ready {
                raster: Some(_), ..
            } => shown,
            PendingImageState::Ready { raster: None, .. } => {
                format!("{shown} (preview unavailable)")
            }
            PendingImageState::Error(message) => {
                format!("{shown}: {}", gakode_core::sanitize(message))
            }
        }
    }
}

/// gakode-chatview has no base64 dependency (see the crate dependency table), so a short
/// hand-rolled encoder covers the places this crate needs it: attaching a pasted image path,
/// a clipboard capture, or the bytes sent to the local decode helper.
pub fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Decoded preview produced by the packaged helper: at most 320x240, row-major RGB.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Raster {
    pub width: u16,
    pub height: u16,
    pub rgb: Vec<u8>,
}

/// `Part` matches `gakode_contracts::Part::Image`'s shape (media type + base64 data already
/// in memory); decoding it is for preview purposes only and never touches the filesystem.
#[derive(Clone, Debug)]
pub(crate) enum Source {
    Path(String),
    Clipboard,
    Part { media_type: String, data: String },
}

#[derive(Debug)]
pub(crate) struct Prepared {
    pub image: Option<Part>,
    pub raster: Option<Raster>,
}

const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const HELPER_STDOUT_CAP: usize = 1024 * 1024;
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(3);
const RASTER_MAX_WIDTH: u16 = 320;
const RASTER_MAX_HEIGHT: u16 = 240;

// Absent outside packaged Nix builds, in which case path attach still works
// (signature-checked, no preview) and clipboard refuses cleanly. `prepare` is the only place
// that reads these; every other function takes the helper/wl-paste path as a plain argument
// so tests can inject `None` or a stub script without depending on, or overriding, the real
// compile-time build configuration.
const GAKODE_IMAGE_HELPER: Option<&str> = option_env!("GAKODE_IMAGE_HELPER");
const GAKODE_WL_PASTE: Option<&str> = option_env!("GAKODE_WL_PASTE");

pub(crate) async fn prepare(source: Source) -> Result<Prepared, String> {
    match source {
        Source::Path(path) => prepare_path(path, GAKODE_IMAGE_HELPER).await,
        Source::Clipboard => prepare_clipboard(GAKODE_WL_PASTE, GAKODE_IMAGE_HELPER).await,
        Source::Part { media_type, data } => {
            prepare_part(media_type, data, GAKODE_IMAGE_HELPER).await
        }
    }
}

async fn prepare_path(path: String, helper: Option<&str>) -> Result<Prepared, String> {
    let media_type = image_media_type(&path).ok_or_else(|| "unsupported image type".to_string())?;
    let bytes = read_path_bounded(path).await?;
    validate_signature(&bytes, media_type)?;
    let data = base64_encode(&bytes);
    let raster = decode_to_raster(media_type, &data, helper).await?;
    Ok(Prepared {
        image: Some(Part::Image {
            media_type: media_type.to_string(),
            data,
        }),
        raster,
    })
}

async fn prepare_clipboard(
    wl_paste: Option<&str>,
    helper: Option<&str>,
) -> Result<Prepared, String> {
    let bytes = capture_clipboard_png(wl_paste).await?;
    validate_signature(&bytes, "image/png")?;
    let data = base64_encode(&bytes);
    let raster = decode_to_raster("image/png", &data, helper).await?;
    Ok(Prepared {
        image: Some(Part::Image {
            media_type: "image/png".to_string(),
            data,
        }),
        raster,
    })
}

async fn prepare_part(
    media_type: String,
    data: String,
    helper: Option<&str>,
) -> Result<Prepared, String> {
    let helper =
        helper.ok_or_else(|| "image preview is not available in this build".to_string())?;
    let raster = decode_to_raster_with(helper, &media_type, &data).await?;
    Ok(Prepared {
        image: None,
        raster: Some(raster),
    })
}

async fn read_path_bounded(path: String) -> Result<Vec<u8>, String> {
    tokio::task::spawn_blocking(move || read_file_bounded(&path))
        .await
        .map_err(|_| "could not read file".to_string())?
}

// Linux's O_NONBLOCK; not exposed by `std::fs::OpenOptions`, but the same value on both
// x86_64 and aarch64 (asm-generic fcntl.h, unlike e.g. alpha/sparc/mips).
const O_NONBLOCK: i32 = 0o4000;

/// Opens `path` before checking it, with `O_NONBLOCK` so a path that now resolves to a FIFO
/// (with no writer) returns immediately from `open()` instead of blocking forever while
/// holding one of only two image job permits; a plain `metadata(path)` check followed by a
/// separate `open(path)` would let the path be swapped to a FIFO in between. `metadata()` is
/// then read from the already-open handle, so the regular-file check applies to the exact
/// inode read from, with no further TOCTOU window. Reads at most `MAX_IMAGE_BYTES + 1` so an
/// oversized file is detected without loading it in full.
fn read_file_bounded(path: &str) -> Result<Vec<u8>, String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
        .map_err(|_| "could not read file".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "could not read file".to_string())?;
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    let mut buf = Vec::new();
    file.by_ref()
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "could not read file".to_string())?;
    if buf.len() > MAX_IMAGE_BYTES {
        return Err("image too large".to_string());
    }
    Ok(buf)
}

fn sniff_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

fn validate_signature(bytes: &[u8], claimed: &str) -> Result<(), String> {
    match sniff_media_type(bytes) {
        Some(sniffed) if sniffed == claimed => Ok(()),
        Some(_) => Err("image content does not match its extension".to_string()),
        None => Err("unrecognized image format".to_string()),
    }
}

async fn capture_clipboard_png(wl_paste: Option<&str>) -> Result<Vec<u8>, String> {
    let wl_paste =
        wl_paste.ok_or_else(|| "clipboard paste is not available in this build".to_string())?;
    run_subprocess(
        wl_paste,
        &["--no-newline", "--type", "image/png"],
        None,
        MAX_IMAGE_BYTES,
        SUBPROCESS_TIMEOUT,
    )
    .await
}

async fn decode_to_raster(
    media_type: &str,
    data: &str,
    helper: Option<&str>,
) -> Result<Option<Raster>, String> {
    let Some(helper) = helper else {
        return Ok(None);
    };
    decode_to_raster_with(helper, media_type, data)
        .await
        .map(Some)
}

async fn decode_to_raster_with(
    helper: &str,
    media_type: &str,
    data: &str,
) -> Result<Raster, String> {
    let input = serde_json::json!({ "media_type": media_type, "data": data }).to_string();
    let output = run_subprocess(
        helper,
        &[],
        Some(input.into_bytes()),
        HELPER_STDOUT_CAP,
        SUBPROCESS_TIMEOUT,
    )
    .await?;
    parse_raster(&output)
}

#[derive(Deserialize)]
struct RawRaster {
    width: u16,
    height: u16,
    rgb: Vec<u8>,
}

fn parse_raster(bytes: &[u8]) -> Result<Raster, String> {
    let raw: RawRaster =
        serde_json::from_slice(bytes).map_err(|_| "invalid helper output".to_string())?;
    if raw.width == 0
        || raw.height == 0
        || raw.width > RASTER_MAX_WIDTH
        || raw.height > RASTER_MAX_HEIGHT
    {
        return Err("invalid helper output".to_string());
    }
    let expected = raw.width as usize * raw.height as usize * 3;
    if raw.rgb.len() != expected {
        return Err("invalid helper output".to_string());
    }
    Ok(Raster {
        width: raw.width,
        height: raw.height,
        rgb: raw.rgb,
    })
}

/// Wayland session values forwarded into an otherwise cleared child environment; nothing else
/// reaches a subprocess handling untrusted clipboard or image data.
const FORWARDED_ENV: &[&str] = &["WAYLAND_DISPLAY", "XDG_RUNTIME_DIR"];

/// Runs `program` with a cleared environment, pumping bounded stdin/stdout concurrently so
/// neither side can deadlock on a full pipe. The entire lifecycle (write, bounded read, then
/// waiting for exit) runs under one `timeout` deadline, with kill-and-reap on every early
/// exit: a helper that writes past `stdout_cap` and keeps writing is killed as soon as the cap
/// is hit rather than waited on, and a helper that closes stdout but keeps running is still
/// bounded by the same deadline instead of hanging in an unbounded `wait()`. `kill_on_drop`
/// also covers cancellation: dropping this future (e.g. the job was discarded) drops `child`
/// and kills the process without waiting for it.
async fn run_subprocess(
    program: &str,
    args: &[&str],
    stdin_data: Option<Vec<u8>>,
    stdout_cap: usize,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in FORWARDED_ENV {
        if let Ok(value) = std::env::var(key) {
            command.env(key, value);
        }
    }
    let mut child = command
        .spawn()
        .map_err(|_| "could not start helper process".to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "could not start helper process".to_string())?;
    let stdin = child.stdin.take();

    let lifecycle = async {
        let write = async move {
            if let (Some(mut stdin), Some(data)) = (stdin, stdin_data) {
                let _ = stdin.write_all(&data).await;
            }
        };
        let read = async {
            let mut buf = Vec::new();
            let result = (&mut stdout)
                .take(stdout_cap as u64 + 1)
                .read_to_end(&mut buf)
                .await;
            (result, buf)
        };
        let ((), (read_result, out)) = tokio::join!(write, read);
        // A read error must never be treated as a complete, successful output.
        if read_result.is_err() {
            return Err("helper process failed".to_string());
        }
        if out.len() > stdout_cap {
            // The child may still be blocked writing into an unread, now-abandoned pipe; it
            // is killed immediately rather than waited on, so an over-cap producer that never
            // exits on its own cannot hang this call.
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("helper output too large".to_string());
        }
        let status = child
            .wait()
            .await
            .map_err(|_| "helper process failed".to_string())?;
        if !status.success() {
            return Err("helper process failed".to_string());
        }
        Ok(out)
    };

    match tokio::time::timeout(timeout, lifecycle).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err("helper process timed out".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_path(label: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        // `label` is last and nanos/count/pid are purely numeric, so a label like "upper.PNG"
        // keeps its own extension as the final path component's extension.
        std::env::temp_dir().join(format!(
            "gakode-chatview-test-{pid}-{nanos}-{count}-{label}"
        ))
    }

    fn write_script(label: &str, body: &str) -> std::path::PathBuf {
        let path = unique_path(label);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .expect("chmod script");
        path
    }

    /// Octal-escaped `printf` format literal for arbitrary bytes, safe to embed inside a
    /// single-quoted shell argument; used to inject raw (including non-UTF-8) bytes into a
    /// stub subprocess's stdout without relying on any `printf` hex-escape extension.
    fn printf_octal_escapes(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("\\{b:03o}")).collect()
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in data {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    /// Caps how many of this module's tests spawn a real child process at once: the sandboxed
    /// test environment has a tight process/resource limit, and running every subprocess test
    /// fully in parallel can make `spawn()` itself fail transiently. This only bounds test
    /// concurrency, not production behavior.
    async fn limit_subprocess_concurrency() -> tokio::sync::SemaphorePermit<'static> {
        static SEM: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
        SEM.get_or_init(|| tokio::sync::Semaphore::new(1))
            .acquire()
            .await
            .expect("semaphore is never closed")
    }

    fn png_chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(tag);
        crc_input.extend_from_slice(data);
        let mut out = Vec::with_capacity(8 + crc_input.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&crc_input);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        out
    }

    /// A real, valid, decodable 1x1 red PNG (8-bit truecolor, one uncompressed/"stored"
    /// DEFLATE block), built by hand so this module needs no image-decoding dependency to
    /// produce its own test fixture.
    fn tiny_png() -> Vec<u8> {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1u32.to_be_bytes()); // width
        ihdr.extend_from_slice(&1u32.to_be_bytes()); // height
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit, truecolor, defaults
        png.extend(png_chunk(b"IHDR", &ihdr));

        let raw = [0u8, 255, 0, 0]; // filter byte (none) + one red pixel
        let mut deflate = vec![0x01]; // BFINAL=1, BTYPE=00 (stored)
        let len = raw.len() as u16;
        deflate.extend_from_slice(&len.to_le_bytes());
        deflate.extend_from_slice(&(!len).to_le_bytes());
        deflate.extend_from_slice(&raw);
        let mut zlib_stream = vec![0x78, 0x01];
        zlib_stream.extend(deflate);
        zlib_stream.extend_from_slice(&adler32(&raw).to_be_bytes());
        png.extend(png_chunk(b"IDAT", &zlib_stream));

        png.extend(png_chunk(b"IEND", &[]));
        png
    }

    const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];

    #[test]
    fn detects_known_extensions() {
        assert_eq!(image_media_type("/tmp/shot.PNG"), Some("image/png"));
        assert_eq!(image_media_type("/tmp/notes.txt"), None);
    }

    #[test]
    fn encodes_known_vectors() {
        assert_eq!(base64_encode(b"man"), "bWFu");
        assert_eq!(base64_encode(b"ma"), "bWE=");
        assert_eq!(base64_encode(b"m"), "bQ==");
    }

    #[tokio::test]
    async fn prepare_path_accepts_an_upper_case_extension_without_a_configured_helper() {
        let path = unique_path("upper.PNG");
        std::fs::write(&path, tiny_png()).unwrap();
        let prepared = prepare_path(path.to_str().unwrap().to_string(), None)
            .await
            .expect("prepare");
        std::fs::remove_file(&path).ok();
        match prepared.image {
            Some(Part::Image { media_type, .. }) => assert_eq!(media_type, "image/png"),
            other => panic!("expected an image part, got {other:?}"),
        }
        assert!(
            prepared.raster.is_none(),
            "no helper was configured for this call"
        );
    }

    #[tokio::test]
    async fn prepare_path_decodes_a_raster_through_a_configured_helper() {
        let _permit = limit_subprocess_concurrency().await;
        let helper = write_script(
            "helper-for-path",
            r#"echo '{"width":1,"height":1,"rgb":[1,2,3]}'"#,
        );
        let path = unique_path("decodable.png");
        std::fs::write(&path, tiny_png()).unwrap();
        let prepared = prepare_path(
            path.to_str().unwrap().to_string(),
            Some(helper.to_str().unwrap()),
        )
        .await
        .expect("prepare");
        std::fs::remove_file(&path).ok();
        std::fs::remove_file(&helper).ok();
        let raster = prepared.raster.expect("raster");
        assert_eq!(
            (raster.width, raster.height, raster.rgb),
            (1, 1, vec![1, 2, 3])
        );
    }

    #[tokio::test]
    async fn prepare_path_accepts_spaces_in_the_path() {
        // No helper injected: this only exercises the path-with-spaces plumbing, deterministic
        // regardless of whether a real decode helper is configured in this build.
        let dir = unique_path("with space dir");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a picture.png");
        std::fs::write(&path, PNG_MAGIC).unwrap();
        let prepared = prepare_path(path.to_str().unwrap().to_string(), None)
            .await
            .expect("prepare");
        std::fs::remove_dir_all(&dir).ok();
        assert!(prepared.image.is_some());
    }

    #[tokio::test]
    async fn prepare_path_rejects_a_png_named_with_a_jpg_extension() {
        let path = unique_path("mismatched.jpg");
        std::fs::write(&path, PNG_MAGIC).unwrap();
        let err = prepare(Source::Path(path.to_str().unwrap().to_string()))
            .await
            .unwrap_err();
        std::fs::remove_file(&path).ok();
        assert_eq!(err, "image content does not match its extension");
    }

    #[tokio::test]
    async fn prepare_path_rejects_unrecognized_image_content() {
        let path = unique_path("not-an-image.png");
        std::fs::write(&path, b"not actually a png").unwrap();
        let err = prepare(Source::Path(path.to_str().unwrap().to_string()))
            .await
            .unwrap_err();
        std::fs::remove_file(&path).ok();
        assert_eq!(err, "unrecognized image format");
    }

    #[tokio::test]
    async fn prepare_path_rejects_oversized_files() {
        let path = unique_path("too-large.png");
        let mut data = PNG_MAGIC.to_vec();
        data.resize(MAX_IMAGE_BYTES + 1024, 0);
        std::fs::write(&path, &data).unwrap();
        let err = prepare(Source::Path(path.to_str().unwrap().to_string()))
            .await
            .unwrap_err();
        std::fs::remove_file(&path).ok();
        assert_eq!(err, "image too large");
    }

    #[tokio::test]
    async fn prepare_path_rejects_non_regular_files() {
        let dir = unique_path("a-directory.png");
        std::fs::create_dir_all(&dir).unwrap();
        let err = prepare(Source::Path(dir.to_str().unwrap().to_string()))
            .await
            .unwrap_err();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(err, "not a regular file");
    }

    #[tokio::test]
    async fn prepare_path_reports_a_safe_error_for_a_missing_file() {
        let err = prepare(Source::Path("/does/not/exist.png".to_string()))
            .await
            .unwrap_err();
        assert_eq!(err, "could not read file");
    }

    #[test]
    fn read_file_bounded_rejects_a_fifo_with_no_writer_within_a_deadline() {
        let path = unique_path("a-fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo");
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let thread_path = path.to_str().unwrap().to_string();
        std::thread::spawn(move || {
            let _ = tx.send(read_file_bounded(&thread_path));
        });
        let result = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("read_file_bounded must not block on open() of a FIFO with no writer");
        std::fs::remove_file(&path).ok();
        assert_eq!(result, Err("not a regular file".to_string()));
    }

    #[test]
    fn read_file_bounded_rejects_a_symlink_to_a_fifo_within_a_deadline() {
        let fifo = unique_path("target-fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success());
        let link = unique_path("link-to-fifo");
        std::os::unix::fs::symlink(&fifo, &link).expect("symlink");
        let (tx, rx) = std::sync::mpsc::channel();
        let thread_path = link.to_str().unwrap().to_string();
        std::thread::spawn(move || {
            let _ = tx.send(read_file_bounded(&thread_path));
        });
        let result = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("read_file_bounded must not block on open() through a symlink to a FIFO");
        std::fs::remove_file(&link).ok();
        std::fs::remove_file(&fifo).ok();
        assert_eq!(result, Err("not a regular file".to_string()));
    }

    #[tokio::test]
    async fn prepare_clipboard_without_a_configured_wl_paste_fails_safely() {
        // Never goes through the real `prepare()`/compile-time constant here, and never spawns
        // anything: this must refuse immediately regardless of what this build has configured,
        // and must never attempt to read the real desktop clipboard.
        let err = prepare_clipboard(None, None).await.unwrap_err();
        assert_eq!(err, "clipboard paste is not available in this build");
    }

    #[tokio::test]
    async fn prepare_clipboard_accepts_a_valid_png_from_a_stub_paste_command() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script(
            "wl-paste-valid",
            &format!("printf '{}'", printf_octal_escapes(&tiny_png())),
        );
        let prepared = prepare_clipboard(Some(script.to_str().unwrap()), None)
            .await
            .expect("prepare");
        std::fs::remove_file(&script).ok();
        match prepared.image {
            Some(Part::Image { media_type, .. }) => assert_eq!(media_type, "image/png"),
            other => panic!("expected an image part, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn prepare_clipboard_rejects_non_png_bytes_from_a_stub_paste_command() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script("wl-paste-not-png", "printf 'not a png'");
        let err = prepare_clipboard(Some(script.to_str().unwrap()), None)
            .await
            .unwrap_err();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "unrecognized image format");
    }

    #[tokio::test]
    async fn capture_clipboard_png_without_a_configured_helper_fails_safely_without_a_subprocess() {
        let err = capture_clipboard_png(None).await.unwrap_err();
        assert_eq!(err, "clipboard paste is not available in this build");
    }

    #[tokio::test]
    async fn capture_clipboard_png_accepts_injected_bytes() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script(
            "wl-paste-ok",
            &format!("printf '{}'", printf_octal_escapes(PNG_MAGIC)),
        );
        let bytes = capture_clipboard_png(Some(script.to_str().unwrap()))
            .await
            .expect("capture");
        std::fs::remove_file(&script).ok();
        assert_eq!(bytes, PNG_MAGIC);
    }

    #[tokio::test]
    async fn capture_clipboard_png_reports_a_safe_error_when_there_is_no_display() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script("wl-paste-no-display", "exit 1");
        let err = capture_clipboard_png(Some(script.to_str().unwrap()))
            .await
            .unwrap_err();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "helper process failed");
    }

    #[tokio::test]
    async fn decode_helper_rejects_malformed_output() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script("helper-bad-output", "echo 'not json'");
        let err = decode_to_raster_with(script.to_str().unwrap(), "image/png", "AAAA")
            .await
            .unwrap_err();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "invalid helper output");
    }

    #[tokio::test]
    async fn decode_helper_rejects_a_raster_too_large_to_be_a_preview() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script(
            "helper-oversized-dims",
            r#"echo '{"width":400,"height":10,"rgb":[]}'"#,
        );
        let err = decode_to_raster_with(script.to_str().unwrap(), "image/png", "AAAA")
            .await
            .unwrap_err();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "invalid helper output");
    }

    #[tokio::test]
    async fn decode_helper_accepts_a_well_formed_raster() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script(
            "helper-good",
            r#"echo '{"width":1,"height":1,"rgb":[10,20,30]}'"#,
        );
        let raster = decode_to_raster_with(script.to_str().unwrap(), "image/png", "AAAA")
            .await
            .expect("decode");
        std::fs::remove_file(&script).ok();
        assert_eq!(raster.width, 1);
        assert_eq!(raster.height, 1);
        assert_eq!(raster.rgb, vec![10, 20, 30]);
    }

    #[tokio::test]
    async fn decodes_a_real_tiny_png_through_the_packaged_helper_when_one_is_configured() {
        let Some(helper) = GAKODE_IMAGE_HELPER else {
            // No packaged helper in this build (e.g. a plain `cargo test` outside the Nix
            // wiring): nothing to exercise here, but this must still pass, not fail.
            return;
        };
        let _permit = limit_subprocess_concurrency().await;
        let data = base64_encode(&tiny_png());
        let raster = decode_to_raster_with(helper, "image/png", &data)
            .await
            .expect("the packaged helper should decode a well-formed PNG");
        // The real helper scales to fit 320x240 and may upscale a tiny source (that range is
        // a valid output bound, not a shrink-only limit), so only the bound and the decoded
        // color -- not the exact 1x1 size -- are asserted here.
        assert!(
            (1..=320).contains(&raster.width),
            "width {} out of bounds",
            raster.width
        );
        assert!(
            (1..=240).contains(&raster.height),
            "height {} out of bounds",
            raster.height
        );
        assert_eq!(
            raster.rgb.len(),
            raster.width as usize * raster.height as usize * 3
        );
        assert_eq!(&raster.rgb[0..3], [255, 0, 0]);
    }

    #[tokio::test]
    async fn subprocess_timeout_kills_and_reaps_a_child_that_never_exits() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script(
            "sleeper",
            "i=0; while [ \"$i\" -lt 2000000000 ]; do i=$((i+1)); done",
        );
        let started = std::time::Instant::now();
        let err = run_subprocess(
            script.to_str().unwrap(),
            &[],
            None,
            1024,
            Duration::from_millis(100),
        )
        .await
        .unwrap_err();
        let elapsed = started.elapsed();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "helper process timed out");
        assert!(
            elapsed < Duration::from_secs(3),
            "expected the child to be killed near the timeout, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn run_subprocess_kills_a_helper_that_writes_past_the_cap_and_keeps_going() {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script("overflow", "while true; do printf '%01024d' 0; done");
        let started = std::time::Instant::now();
        let err = run_subprocess(
            script.to_str().unwrap(),
            &[],
            None,
            64,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        let elapsed = started.elapsed();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "helper output too large");
        assert!(
            elapsed < Duration::from_secs(2),
            "expected an immediate cap-triggered kill instead of waiting, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn run_subprocess_does_not_hang_waiting_for_a_helper_that_closes_stdout_but_keeps_running()
     {
        let _permit = limit_subprocess_concurrency().await;
        let script = write_script(
            "closes-stdout",
            "printf ok; exec 1>&-; i=0; while [ \"$i\" -lt 2000000000 ]; do i=$((i+1)); done",
        );
        let started = std::time::Instant::now();
        let err = run_subprocess(
            script.to_str().unwrap(),
            &[],
            None,
            1024,
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        let elapsed = started.elapsed();
        std::fs::remove_file(&script).ok();
        assert_eq!(err, "helper process timed out");
        assert!(
            elapsed < Duration::from_secs(3),
            "expected the overall deadline to bound wait(), not the busy loop, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn part_source_never_touches_the_filesystem_and_fails_safely_without_a_helper() {
        let err = prepare_part("image/png".to_string(), base64_encode(PNG_MAGIC), None)
            .await
            .unwrap_err();
        assert_eq!(err, "image preview is not available in this build");
    }

    #[tokio::test]
    async fn part_source_decodes_through_a_configured_helper_without_touching_the_filesystem() {
        let _permit = limit_subprocess_concurrency().await;
        let helper = write_script(
            "helper-for-part",
            r#"echo '{"width":1,"height":1,"rgb":[4,5,6]}'"#,
        );
        let prepared = prepare_part(
            "image/png".to_string(),
            base64_encode(&tiny_png()),
            Some(helper.to_str().unwrap()),
        )
        .await
        .expect("prepare");
        std::fs::remove_file(&helper).ok();
        assert!(prepared.image.is_none());
        let raster = prepared.raster.expect("raster");
        assert_eq!(
            (raster.width, raster.height, raster.rgb),
            (1, 1, vec![4, 5, 6])
        );
    }
}
