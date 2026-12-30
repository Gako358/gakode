use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use gakode_contracts::{ChatStore, LogBody, LogRecord};
use gakode_core::{ChatId, Paths, sha256_hex};

const LOG_VERSION: u32 = 1;
const LOG_FILE: &str = "log.jsonl";
const BLOBS_DIR: &str = "blobs";
const FILE_MODE: u32 = 0o600;
const DIR_MODE: u32 = 0o700;

/// Append-only, one-record-per-line chat log with content-addressed blobs, laid out as
/// `<root>/<chat>/log.jsonl` and `<root>/<chat>/blobs/<sha256>`.
pub struct JsonlStore {
    root: PathBuf,
    seqs: Mutex<HashMap<ChatId, u64>>,
}

impl JsonlStore {
    pub fn open(paths: &Paths) -> io::Result<Arc<Self>> {
        let root = paths.chats();
        ensure_dir(&root)?;
        Ok(Arc::new(Self {
            root,
            seqs: Mutex::new(HashMap::new()),
        }))
    }

    fn chat_dir(&self, chat: &ChatId) -> PathBuf {
        self.root.join(chat.as_str())
    }

    fn log_path(&self, chat: &ChatId) -> PathBuf {
        self.chat_dir(chat).join(LOG_FILE)
    }

    fn blobs_dir(&self, chat: &ChatId) -> PathBuf {
        self.chat_dir(chat).join(BLOBS_DIR)
    }

    fn append_record(
        &self,
        chat: &ChatId,
        body: LogBody,
        is_create: bool,
    ) -> io::Result<LogRecord> {
        validate_name(chat.as_str())?;
        let dir = self.chat_dir(chat);
        let path = self.log_path(chat);

        let mut seqs = self.seqs.lock().expect("store lock poisoned");
        let seq = if is_create {
            if path.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "chat already exists",
                ));
            }
            ensure_dir(&dir)?;
            1
        } else {
            ensure_dir(&dir)?;
            match seqs.get(chat) {
                Some(&last) => last + 1,
                None => last_seq(&path)? + 1,
            }
        };

        let record = LogRecord {
            v: LOG_VERSION,
            seq,
            at: now_ms(),
            body,
        };
        append_bytes(&path, &record)?;
        seqs.insert(chat.clone(), seq);
        Ok(record)
    }
}

impl ChatStore for JsonlStore {
    fn create(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.append_record(chat, body, true)
    }

    fn append(&self, chat: &ChatId, body: LogBody) -> io::Result<LogRecord> {
        self.append_record(chat, body, false)
    }

    fn read(&self, chat: &ChatId) -> io::Result<Vec<LogRecord>> {
        validate_name(chat.as_str())?;
        read_records(&self.log_path(chat))
    }

    fn list(&self) -> io::Result<Vec<ChatId>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if validate_name(&name).is_ok() {
                out.push(ChatId::from(name));
            }
        }
        Ok(out)
    }

    fn delete(&self, chat: &ChatId) -> io::Result<()> {
        validate_name(chat.as_str())?;
        self.seqs.lock().expect("store lock poisoned").remove(chat);
        match fs::remove_dir_all(self.chat_dir(chat)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn put_blob(&self, chat: &ChatId, data: &[u8]) -> io::Result<String> {
        validate_name(chat.as_str())?;
        let sha = sha256_hex(data);
        let dir = self.blobs_dir(chat);
        ensure_dir(&dir)?;

        let final_path = dir.join(&sha);
        let tmp_name = format!(".{sha}.tmp-{}-{}", std::process::id(), unique_suffix());
        let tmp_path = dir.join(&tmp_name);
        {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(FILE_MODE)
                .open(&tmp_path)?;
            file.write_all(data)?;
            file.flush()?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, &final_path)?;
        Ok(sha)
    }

    fn get_blob(&self, chat: &ChatId, sha: &str) -> io::Result<Vec<u8>> {
        validate_name(chat.as_str())?;
        validate_name(sha)?;
        fs::read(self.blobs_dir(chat).join(sha))
    }
}

fn validate_name(name: &str) -> io::Result<()> {
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\0');
    if plain {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a plain file name",
        ))
    }
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(DIR_MODE))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Returns the seq of the last valid record, truncating away any torn tail so the file is
/// clean before the caller appends to it. 0 when the chat has no valid record yet.
fn last_seq(path: &Path) -> io::Result<u64> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let (records, valid_len) = scan_records(&data)?;
    if valid_len < data.len() {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(valid_len as u64)?;
    }
    Ok(records.last().map(|r| r.seq).unwrap_or(0))
}

fn append_bytes(path: &Path, record: &LogRecord) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(FILE_MODE)
        .open(path)?;

    let len = file.metadata()?.len();
    if len > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last_byte = [0u8; 1];
        file.read_exact(&mut last_byte)?;
        if last_byte[0] != b'\n' {
            file.seek(SeekFrom::End(0))?;
            file.write_all(b"\n")?;
        }
    }

    file.seek(SeekFrom::End(0))?;
    let json =
        serde_json::to_string(record).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    file.write_all(json.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()?;
    if matches!(record.body, LogBody::TurnFinished { .. }) {
        file.sync_data()?;
    }
    Ok(())
}

fn read_records(path: &Path) -> io::Result<Vec<LogRecord>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let (records, _) = scan_records(&data)?;
    Ok(records)
}

fn parse_line(line: &[u8]) -> Option<LogRecord> {
    std::str::from_utf8(line)
        .ok()
        .and_then(|s| serde_json::from_str(s).ok())
}

/// Scans newline-delimited records from raw bytes. A last line with no trailing newline is
/// kept when it is itself a complete, valid record; otherwise it is a torn write and is
/// dropped. Lines are decoded one at a time so a multi-byte character split by a torn tail
/// never poisons the earlier, complete lines. Returns the records and the byte length of the
/// valid prefix (data with any torn tail excluded).
fn scan_records(data: &[u8]) -> io::Result<(Vec<LogRecord>, usize)> {
    let mut records = Vec::new();
    let mut valid_len = 0usize;
    let mut pos = 0usize;
    while pos < data.len() {
        match data[pos..].iter().position(|&b| b == b'\n') {
            Some(rel) => {
                let line = &data[pos..pos + rel];
                let Some(record) = parse_line(line) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "corrupt log record",
                    ));
                };
                records.push(record);
                pos += rel + 1;
                valid_len = pos;
            }
            None => {
                let line = &data[pos..];
                if let Some(record) = parse_line(line) {
                    records.push(record);
                    valid_len = data.len();
                }
                break;
            }
        }
    }
    Ok((records, valid_len))
}
