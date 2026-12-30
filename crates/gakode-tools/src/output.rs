use std::io::Write;
use std::path::PathBuf;

use rustix::fs::{self as rfs, Mode, OFlags};

/// Output above `output_bytes` is cut in the middle. The full text goes to
/// `/tmp/gakode/<call>.txt`, named in the returned text. The directory and the file are
/// created privately (0700, 0600) and never through a symlink: a pre-existing `/tmp/gakode`
/// that is a symlink, or a `<call>.txt` entry that already exists (planted by another user of
/// the shared, world-writable `/tmp`), is refused rather than written through.
pub fn limit_output(text: String, output_bytes: usize, call_id: &str) -> String {
    if output_bytes == 0 || text.len() <= output_bytes {
        return text;
    }
    let Some(full_path) = write_private_dump(call_id, text.as_bytes()) else {
        return text;
    };
    let half = output_bytes / 2;
    let head = prefix(&text, half);
    let tail = suffix(&text, output_bytes - head.len());
    format!(
        "{head}\n...cut, full output: {}...\n{tail}",
        full_path.display()
    )
}

fn ensure_private_dir() -> Option<rustix::fd::OwnedFd> {
    let dir_flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC;
    if let Ok(fd) = rfs::open("/tmp/gakode", dir_flags, Mode::empty()) {
        return Some(fd);
    }
    // Does not exist (or is not a plain directory we can open): create it. `mkdir` fails
    // outright if a symlink or anything else already occupies the name.
    let _ = rfs::mkdir("/tmp/gakode", Mode::from_raw_mode(0o700));
    rfs::open("/tmp/gakode", dir_flags, Mode::empty()).ok()
}

fn write_private_dump(call_id: &str, content: &[u8]) -> Option<PathBuf> {
    let dir_fd = ensure_private_dir()?;
    let name = format!("{call_id}.txt");
    let fd = rfs::openat(
        &dir_fd,
        name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .ok()?;
    let mut file = std::fs::File::from(fd);
    file.write_all(content).ok()?;
    Some(PathBuf::from("/tmp/gakode").join(name))
}

fn prefix(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn suffix(s: &str, max: usize) -> &str {
    let len = s.len();
    let mut start = len.saturating_sub(max);
    while start < len && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}
