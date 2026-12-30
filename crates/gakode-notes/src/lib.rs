use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration, Local, NaiveDate};
use thiserror::Error;

const TASKS_TEMPLATE: &str = "#+title: Tasks\n\n* Inbox\n\n* Actions\n";
const ORG_ROAM_DAILY_HEADER: &str = "#+title: {date} {weekday}\n\n[[roam:{month}]]\n\n";
const DAY_TEMPLATE: &str = "* Top 3\n- [ ] \n- [ ] \n- [ ] \n\n* Schedule\n\n* Notes\n\n* Shutdown\n- [ ] Mark finished tasks DONE in tasks.org\n- [ ] Empty the Inbox (refile with C-c C-w)\n- [ ] Schedule tomorrow's NEXT tasks (C-c C-s)\n- [ ] Write tomorrow's Top 3 (C-x o P)\n";

pub struct Notes {
    pub dir: PathBuf,
}

#[derive(Debug, Error)]
pub enum NotesError {
    #[error("missing top-level heading: {0}")]
    MissingHeading(String),
    #[error("duplicate top-level heading: {0}")]
    DuplicateHeading(String),
    #[error("file changed while updating")]
    Changed,
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl Notes {
    pub fn capture(&self, text: &str, now: SystemTime) -> Result<(), NotesError> {
        let path = self.dir.join("tasks.org");
        let (bytes, snapshot) = load_or_create(&path, TASKS_TEMPLATE.as_bytes())?;
        validate_unique_headings(&bytes, &["Inbox", "Actions"])?;

        let mut updated = bytes;
        let insert_at = inbox_insert_offset(&updated)
            .ok_or_else(|| NotesError::MissingHeading("Inbox".to_string()))?;

        let timestamp = format_inactive_timestamp(now);
        let separator = if insert_at == updated.len() && !updated.ends_with(b"\n") {
            "\n"
        } else {
            ""
        };
        let entry = format!("{separator}** TODO {text}\n  {timestamp}\n");
        updated.splice(insert_at..insert_at, entry.bytes());

        write_if_unchanged(&path, Some(&snapshot), &updated)
    }

    pub fn tasks(&self) -> Result<PathBuf, NotesError> {
        let path = self.dir.join("tasks.org");
        let (bytes, _) = load_or_create(&path, TASKS_TEMPLATE.as_bytes())?;
        validate_unique_headings(&bytes, &["Inbox", "Actions"])?;
        Ok(path)
    }

    pub fn day(&self, now: SystemTime, offset_days: i64) -> Result<PathBuf, NotesError> {
        let local = local_date_with_offset(now, Duration::try_days(offset_days))?;
        let path = self
            .dir
            .join("Backlog")
            .join(local.format("%Y-%m-%d.org").to_string());

        let header = day_header(local);
        let (bytes, snapshot) = load_or_create(&path, header.as_bytes())?;

        match top_level_heading_count(&bytes, "Top 3") {
            0 => {
                let mut updated = bytes;
                if !updated.ends_with(b"\n") {
                    updated.push(b'\n');
                }
                updated.push(b'\n');
                updated.extend_from_slice(DAY_TEMPLATE.as_bytes());
                write_if_unchanged(&path, Some(&snapshot), &updated)?;
            }
            1 => {}
            _ => return Err(NotesError::DuplicateHeading("Top 3".to_string())),
        }

        Ok(path)
    }

    pub fn week(&self, now: SystemTime, offset_weeks: i64) -> Result<PathBuf, NotesError> {
        let local = local_date_with_offset(now, Duration::try_weeks(offset_weeks))?;
        let week_name = local.format("%G-W%V.org").to_string();
        let path = self.dir.join("Planning").join(&week_name);

        let (bytes, snapshot) = load_or_create(&path, week_template(&week_name).as_bytes())?;

        let outcomes = top_level_heading_count(&bytes, "Outcomes");
        if outcomes > 1 {
            return Err(NotesError::DuplicateHeading("Outcomes".to_string()));
        }

        let review = top_level_heading_count(&bytes, "Review");
        if review > 1 {
            return Err(NotesError::DuplicateHeading("Review".to_string()));
        }

        if outcomes == 0 || review == 0 {
            let mut updated = bytes;
            if outcomes == 0 {
                append_top_level_heading(&mut updated, "Outcomes");
            }
            if review == 0 {
                append_top_level_heading(&mut updated, "Review");
            }
            write_if_unchanged(&path, Some(&snapshot), &updated)?;
        }

        Ok(path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    stamp: Option<Stamp>,
    bytes: Option<Vec<u8>>,
}

fn load_or_create(path: &Path, initial: &[u8]) -> Result<(Vec<u8>, Snapshot), NotesError> {
    if read_snapshot(path)?.is_none() {
        match write_if_unchanged(path, None, initial) {
            Ok(()) | Err(NotesError::Changed) => {}
            Err(err) => return Err(err),
        }
    }

    let (bytes, stamp) = read_snapshot(path)?.ok_or(NotesError::Changed)?;
    Ok((
        bytes.clone(),
        Snapshot {
            stamp: Some(stamp),
            bytes: Some(bytes),
        },
    ))
}

fn capture_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match fs::metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            let mode = meta.permissions().mode();

            Ok(Some(Stamp {
                len: meta.len(),
                modified: meta.modified().ok(),
                #[cfg(unix)]
                mode,
            }))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn read_snapshot(path: &Path) -> Result<Option<(Vec<u8>, Stamp)>, NotesError> {
    loop {
        let Some(before) = capture_stamp(path)? else {
            return Ok(None);
        };

        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };

        let Some(after) = capture_stamp(path)? else {
            continue;
        };

        if before == after && after.len == bytes.len() as u64 {
            return Ok(Some((bytes, after)));
        }
    }
}

fn snapshot_matches(path: &Path, expected: Option<&Snapshot>) -> Result<bool, NotesError> {
    let current = read_snapshot(path)?;
    match (expected, current) {
        (None, None) => Ok(true),
        (None, Some(_)) => Ok(false),
        (Some(expected), None) => Ok(expected.stamp.is_none()),
        (Some(expected), Some((bytes, stamp))) => {
            if expected.stamp != Some(stamp) {
                return Ok(false);
            }
            Ok(expected
                .bytes
                .as_deref()
                .is_none_or(|value| value == bytes.as_slice()))
        }
    }
}

fn write_if_unchanged(
    path: &Path,
    expected: Option<&Snapshot>,
    bytes: &[u8],
) -> Result<(), NotesError> {
    let _lock = lock_parent(path)?;
    if !snapshot_matches(path, expected)? {
        return Err(NotesError::Changed);
    }
    atomic_write(path, expected, bytes)
}

fn lock_parent(path: &Path) -> io::Result<File> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let lock_path = parent.join(".gakode-notes.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;

    file.lock()?;
    Ok(file)
}

fn open_restrictive_new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

fn atomic_write(path: &Path, expected: Option<&Snapshot>, bytes: &[u8]) -> Result<(), NotesError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "path has no valid file name")
        })?;

    let temp_name = format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    );
    let temp_path = path.with_file_name(temp_name);

    let write_result = (|| -> Result<(), NotesError> {
        #[cfg(unix)]
        let existing_mode = fs::metadata(path)
            .ok()
            .map(|meta| meta.permissions().mode());

        let mut file = open_restrictive_new_file(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;

        #[cfg(unix)]
        if let Some(mode) = existing_mode {
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(mode))?;
        }

        if !snapshot_matches(path, expected)? {
            return Err(NotesError::Changed);
        }

        fs::rename(&temp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }

    write_result
}

fn validate_unique_headings(bytes: &[u8], headings: &[&str]) -> Result<(), NotesError> {
    for &heading in headings {
        match top_level_heading_count(bytes, heading) {
            0 => return Err(NotesError::MissingHeading(heading.to_string())),
            1 => {}
            _ => return Err(NotesError::DuplicateHeading(heading.to_string())),
        }
    }
    Ok(())
}

fn top_level_heading_count(bytes: &[u8], heading: &str) -> usize {
    let mut count = 0;
    for line in bytes.split(|byte| *byte == b'\n') {
        if matches_heading_line(line, heading) {
            count += 1;
        }
    }
    count
}

fn inbox_insert_offset(bytes: &[u8]) -> Option<usize> {
    let mut line_start = 0usize;
    let mut found_inbox = false;

    while line_start <= bytes.len() {
        let line_end = bytes[line_start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| line_start + index);
        let line = &bytes[line_start..line_end];

        if found_inbox && is_top_level_heading(line) {
            return Some(line_start);
        }

        if matches_heading_line(line, "Inbox") {
            found_inbox = true;
        }

        if line_end == bytes.len() {
            break;
        }
        line_start = line_end + 1;
    }

    found_inbox.then_some(bytes.len())
}

fn append_top_level_heading(bytes: &mut Vec<u8>, heading: &str) {
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.push(b'\n');
    bytes.extend_from_slice(format!("* {heading}\n").as_bytes());
}

fn local_date_with_offset(
    now: SystemTime,
    offset: Option<Duration>,
) -> Result<NaiveDate, NotesError> {
    let date = DateTime::<Local>::from(now).date_naive();
    offset
        .and_then(|delta| date.checked_add_signed(delta))
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "calendar offset out of range").into()
        })
}

fn day_header(local: NaiveDate) -> String {
    ORG_ROAM_DAILY_HEADER
        .replace("{date}", &local.format("%Y-%m-%d").to_string())
        .replace("{weekday}", &local.format("%a").to_string())
        .replace("{month}", &local.format("%Y-%B").to_string())
}

fn week_template(name: &str) -> String {
    format!(
        "#+title: {name}\n\n* Outcomes\n1. \n2. \n3. \n\n* Commitments\n\n* Review\n** Done\n** Slipped\n** Carry over\n"
    )
}

fn format_inactive_timestamp(now: SystemTime) -> String {
    let local = DateTime::<Local>::from(now);
    format!("[{}]", local.format("%Y-%m-%d %a %H:%M"))
}

fn matches_heading_line(line: &[u8], heading: &str) -> bool {
    let line = strip_cr(line);
    let Some(rest) = line.strip_prefix(b"* ") else {
        return false;
    };
    if !rest.starts_with(heading.as_bytes()) {
        return false;
    }
    rest[heading.len()..]
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\t'))
}

fn is_top_level_heading(line: &[u8]) -> bool {
    let line = strip_cr(line);
    matches!(line, [b'*', b' ', ..])
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::sync::Arc;
    use std::sync::Barrier;
    use std::thread;

    use chrono::{LocalResult, TimeZone};

    fn temp_dir(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "gakode-notes-{name}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn local_time(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> SystemTime {
        let date = NaiveDate::from_ymd_opt(year, month, day)
            .expect("valid date")
            .and_hms_opt(hour, minute, 0)
            .expect("valid time");
        let local = match Local.from_local_datetime(&date) {
            LocalResult::Single(value) => value,
            LocalResult::Ambiguous(first, _) => first,
            LocalResult::None => Local.from_utc_datetime(&date),
        };
        SystemTime::from(local)
    }

    #[test]
    fn tasks_creates_file_with_required_headings() {
        let root = temp_dir("tasks-create");
        let notes = Notes { dir: root.clone() };

        let path = notes.tasks().expect("tasks path");
        assert_eq!(path, root.join("tasks.org"));

        let body = fs::read_to_string(path).expect("tasks file");
        assert_eq!(body, TASKS_TEMPLATE);
    }

    #[test]
    fn tasks_rejects_missing_or_duplicate_required_headings() {
        let missing_root = temp_dir("tasks-missing");
        let missing_tasks = missing_root.join("tasks.org");
        fs::write(&missing_tasks, "* Inbox\n").expect("write missing tasks");
        let notes = Notes {
            dir: missing_root.clone(),
        };

        let err = notes.tasks().expect_err("missing Actions should fail");
        assert!(matches!(err, NotesError::MissingHeading(ref value) if value == "Actions"));

        let duplicate_root = temp_dir("tasks-duplicate");
        let duplicate_tasks = duplicate_root.join("tasks.org");
        fs::write(&duplicate_tasks, "* Inbox\n* Inbox\n* Actions\n")
            .expect("write duplicate tasks");
        let notes = Notes {
            dir: duplicate_root.clone(),
        };

        let err = notes.tasks().expect_err("duplicate Inbox should fail");
        assert!(matches!(err, NotesError::DuplicateHeading(ref value) if value == "Inbox"));
    }

    #[test]
    fn capture_preserves_all_other_bytes_and_adds_timestamped_todo() {
        let root = temp_dir("capture-preserve");
        let tasks = root.join("tasks.org");
        let original = concat!(
            "#+title: Tasks\n",
            "\n",
            "* Inbox\n",
            "\n",
            "** TODO Existing\n",
            "\n",
            "* Actions\n",
            "- Keep byte sequence untouched\n",
            "\n",
            "* Extra\n",
            "raw-bytes-1\n"
        );
        fs::write(&tasks, original).expect("write tasks");

        let notes = Notes { dir: root };
        let when = local_time(2026, 1, 2, 3, 4);
        notes.capture("Capture me", when).expect("capture succeeds");

        let updated = fs::read(&tasks).expect("read tasks");
        let insert_at = inbox_insert_offset(original.as_bytes()).expect("inbox offset");
        assert_eq!(&updated[..insert_at], &original.as_bytes()[..insert_at]);

        let expected_entry = b"** TODO Capture me\n  [2026-01-02 Fri 03:04]\n";
        assert_eq!(
            &updated[insert_at..insert_at + expected_entry.len()],
            expected_entry
        );

        assert_eq!(
            &updated[insert_at + expected_entry.len()..],
            &original.as_bytes()[insert_at..]
        );
    }

    #[test]
    fn capture_inserts_separator_after_unterminated_final_inbox() {
        let root = temp_dir("capture-unterminated-inbox");
        let tasks = root.join("tasks.org");
        let original = "* Actions\n- [ ] Existing\n* Inbox";
        fs::write(&tasks, original).expect("write tasks");

        let notes = Notes { dir: root };
        let when = local_time(2026, 1, 2, 3, 4);
        notes.capture("Capture me", when).expect("capture succeeds");

        let updated = fs::read(&tasks).expect("read tasks");
        let prefix = original.as_bytes();
        assert_eq!(&updated[..prefix.len()], prefix);

        let expected_suffix = b"\n** TODO Capture me\n  [2026-01-02 Fri 03:04]\n";
        assert_eq!(&updated[prefix.len()..], expected_suffix);
    }

    #[cfg(unix)]
    #[test]
    fn new_files_are_restrictive_and_existing_permissions_are_preserved() {
        let root = temp_dir("permissions");
        let notes = Notes { dir: root.clone() };

        let tasks_path = notes.tasks().expect("create tasks");
        let new_mode = fs::metadata(&tasks_path)
            .expect("tasks metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(new_mode, 0o600);

        fs::set_permissions(&tasks_path, fs::Permissions::from_mode(0o640))
            .expect("set permissions");

        notes
            .capture("Keep mode", local_time(2026, 1, 2, 3, 4))
            .expect("capture");

        let preserved_mode = fs::metadata(tasks_path)
            .expect("tasks metadata after capture")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(preserved_mode, 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn temporary_files_start_at_0600_before_writes() {
        let root = temp_dir("temp-mode");
        let temp_path = root.join(".candidate.tmp");

        let _file = open_restrictive_new_file(&temp_path).expect("create temp file");

        let mode = fs::metadata(&temp_path)
            .expect("temp metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn lock_errors_fail_closed_before_writing() {
        let root = temp_dir("lock-error");
        let tasks_path = root.join("tasks.org");
        fs::create_dir(root.join(".gakode-notes.lock")).expect("create lock directory");

        let err = write_if_unchanged(&tasks_path, None, TASKS_TEMPLATE.as_bytes())
            .expect_err("lock path error should fail closed");

        assert!(
            matches!(err, NotesError::Io(error) if error.kind() == io::ErrorKind::IsADirectory)
        );
        assert!(!tasks_path.exists());
    }

    #[test]
    fn day_file_is_idempotent() {
        let root = temp_dir("day-idempotent");
        let notes = Notes { dir: root.clone() };
        let when = local_time(2026, 5, 6, 10, 0);

        let path = notes.day(when, 0).expect("create day");
        let first = fs::read(&path).expect("first read");

        let path_again = notes.day(when, 0).expect("second day call");
        assert_eq!(path, path_again);

        let second = fs::read(path_again).expect("second read");
        assert_eq!(first, second);
        assert_eq!(top_level_heading_count(&second, "Top 3"), 1);
    }

    #[test]
    fn week_rejects_duplicate_outcomes_without_writing() {
        let root = temp_dir("week-duplicate");
        let notes = Notes { dir: root.clone() };
        let when = local_time(2026, 5, 6, 10, 0);
        let week = DateTime::<Local>::from(when)
            .format("%G-W%V.org")
            .to_string();
        let path = root.join("Planning").join(week);
        fs::create_dir_all(path.parent().expect("week parent")).expect("create week parent");
        fs::write(
            &path,
            "#+title: duplicate\n\n* Outcomes\n1.\n\n* Outcomes\n2.\n\n* Review\n",
        )
        .expect("write duplicate week");
        let before = fs::read(&path).expect("read duplicate week");

        let err = notes
            .week(when, 0)
            .expect_err("duplicate Outcomes must fail");
        assert!(matches!(err, NotesError::DuplicateHeading(ref value) if value == "Outcomes"));

        let after = fs::read(path).expect("read duplicate week after");
        assert_eq!(before, after);
    }

    #[test]
    fn changed_error_when_file_mutates_between_read_and_write() {
        let root = temp_dir("changed-detect");
        let tasks = root.join("tasks.org");
        fs::write(&tasks, TASKS_TEMPLATE).expect("write baseline tasks");

        let (initial, snapshot) =
            load_or_create(&tasks, TASKS_TEMPLATE.as_bytes()).expect("load baseline snapshot");

        fs::write(&tasks, "# changed\n").expect("external write");

        let result = write_if_unchanged(&tasks, Some(&snapshot), &initial);
        assert!(matches!(result, Err(NotesError::Changed)));
    }

    #[test]
    fn create_detects_external_creation_before_write() {
        let root = temp_dir("creation-detect");
        let tasks = root.join("tasks.org");

        fs::write(&tasks, "created elsewhere\n").expect("external creation");

        let result = write_if_unchanged(&tasks, None, TASKS_TEMPLATE.as_bytes());
        assert!(matches!(result, Err(NotesError::Changed)));
    }

    #[test]
    fn concurrent_writers_never_report_two_successes_with_lost_update() {
        let root = temp_dir("capture-concurrency");
        let tasks = root.join("tasks.org");
        fs::write(&tasks, TASKS_TEMPLATE).expect("write baseline tasks");

        let barrier = Arc::new(Barrier::new(2));

        let path_a = tasks.clone();
        let barrier_a = barrier.clone();
        let t1 = thread::spawn(move || {
            let (mut bytes, snapshot) =
                load_or_create(&path_a, TASKS_TEMPLATE.as_bytes()).expect("thread A snapshot");
            bytes.extend_from_slice(b"\n** TODO from A\n");
            barrier_a.wait();
            write_if_unchanged(&path_a, Some(&snapshot), &bytes)
        });

        let path_b = tasks.clone();
        let barrier_b = barrier.clone();
        let t2 = thread::spawn(move || {
            let (mut bytes, snapshot) =
                load_or_create(&path_b, TASKS_TEMPLATE.as_bytes()).expect("thread B snapshot");
            bytes.extend_from_slice(b"\n** TODO from B\n");
            barrier_b.wait();
            write_if_unchanged(&path_b, Some(&snapshot), &bytes)
        });

        let r1 = t1.join().expect("thread A join");
        let r2 = t2.join().expect("thread B join");
        let successes = usize::from(r1.is_ok()) + usize::from(r2.is_ok());

        let final_bytes = fs::read(tasks).expect("final tasks content");
        let has_a = final_bytes
            .windows(b"** TODO from A\n".len())
            .any(|w| w == b"** TODO from A\n");
        let has_b = final_bytes
            .windows(b"** TODO from B\n".len())
            .any(|w| w == b"** TODO from B\n");

        assert!(successes <= 2);
        if successes == 2 {
            assert!(
                has_a && has_b,
                "both writes succeeded but one update was lost"
            );
        } else {
            assert!(
                matches!(r1, Err(NotesError::Changed)) || matches!(r2, Err(NotesError::Changed))
            );
            assert!(
                has_a ^ has_b,
                "single successful write must be reflected in file"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn day_and_week_cross_dst_at_local_midnight() {
        // Give only this test process a DST zone, independent of host zoneinfo.
        const ZONE: &str = "EST5EDT,M3.2.0,M11.1.0";
        if std::env::var("TZ").as_deref() != Ok(ZONE) {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(thread::current().name().expect("test name"))
                .env("TZ", ZONE)
                .status()
                .expect("run test in DST zone");
            assert!(status.success());
            return;
        }

        for (month, day, hours) in [(3, 8, 23), (11, 1, 25)] {
            let midnight = local_time(2026, month, day, 0, 0);
            let next = local_time(2026, month, day + 1, 0, 0);
            assert_eq!(
                next.duration_since(midnight).unwrap().as_secs(),
                hours * 3600
            );
        }

        let root = temp_dir("dst");
        let notes = Notes { dir: root.clone() };
        let spring = notes.day(local_time(2026, 3, 7, 23, 30), 1).unwrap();
        assert_eq!(spring, root.join("Backlog/2026-03-08.org"));
        assert!(
            fs::read_to_string(spring)
                .unwrap()
                .starts_with("#+title: 2026-03-08 Sun\n\n[[roam:2026-March]]\n\n")
        );
        assert_eq!(
            notes.day(local_time(2026, 11, 1, 0, 30), 1).unwrap(),
            root.join("Backlog/2026-11-02.org")
        );
        assert_eq!(
            notes.week(local_time(2026, 3, 1, 23, 30), 1).unwrap(),
            root.join("Planning/2026-W10.org")
        );
        assert_eq!(
            notes.week(local_time(2026, 10, 26, 0, 30), 1).unwrap(),
            root.join("Planning/2026-W45.org")
        );
    }

    #[test]
    fn week_uses_iso_year_across_new_year() {
        let root = temp_dir("iso-year");
        let notes = Notes { dir: root.clone() };
        for (when, offset, name) in [
            (local_time(2019, 12, 30, 12, 0), 0, "2020-W01.org"),
            (local_time(2021, 1, 1, 12, 0), 0, "2020-W53.org"),
            (local_time(2021, 1, 8, 12, 0), -1, "2020-W53.org"),
            (local_time(2026, 12, 31, 23, 30), 1, "2027-W01.org"),
        ] {
            assert_eq!(
                notes.week(when, offset).unwrap(),
                root.join("Planning").join(name)
            );
        }
    }

    #[test]
    fn invalid_calendar_offsets_fail_before_creating_files() {
        let root = temp_dir("invalid-offset");
        let notes = Notes { dir: root.clone() };
        for offset in [i64::MIN, -100_000_000, 100_000_000, i64::MAX] {
            for result in [
                notes.day(UNIX_EPOCH, offset),
                notes.week(UNIX_EPOCH, offset),
            ] {
                assert!(
                    matches!(result, Err(NotesError::Io(e)) if e.kind() == io::ErrorKind::InvalidInput)
                );
            }
        }
        assert!(fs::read_dir(root).unwrap().next().is_none());
    }
}
