use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gakode_contracts::{ChatStore, LogBody, LogRecord};
use gakode_core::{ChatId, Paths};
use gakode_store::JsonlStore;

fn temp_base(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "gakode-store-test-{name}-{}-{nanos}",
        std::process::id()
    ))
}

fn test_paths(name: &str) -> Paths {
    let base = temp_base(name);
    Paths {
        config_file: base.join("config.json"),
        state_dir: base.join("state"),
        runtime_dir: base.join("run"),
    }
}

fn notice(text: &str) -> LogBody {
    LogBody::Notice {
        text: text.to_string(),
    }
}

#[test]
fn open_is_rooted_at_paths_chats() {
    let paths = test_paths("open");
    let store = JsonlStore::open(&paths).unwrap();
    let chat = ChatId::new();
    store.create(&chat, notice("hi")).unwrap();

    assert!(paths.chats().join(chat.as_str()).join("log.jsonl").exists());
}

#[test]
fn sequence_numbers_after_reopening() {
    let paths = test_paths("reopen");
    let chat = ChatId::new();
    {
        let store = JsonlStore::open(&paths).unwrap();
        store.create(&chat, notice("one")).unwrap();
        store.append(&chat, notice("two")).unwrap();
    }

    let store = JsonlStore::open(&paths).unwrap();
    let record = store.append(&chat, notice("three")).unwrap();
    assert_eq!(record.seq, 3);

    let records = store.read(&chat).unwrap();
    let seqs: Vec<u64> = records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);
}

#[test]
fn file_and_directory_modes() {
    let paths = test_paths("modes");
    let store = JsonlStore::open(&paths).unwrap();
    let chat = ChatId::new();
    store.create(&chat, notice("hi")).unwrap();
    store.put_blob(&chat, b"payload").unwrap();

    let chat_dir = paths.chats().join(chat.as_str());
    let log_path = chat_dir.join("log.jsonl");
    let blobs_dir = chat_dir.join("blobs");

    for dir in [&paths.chats(), &chat_dir, &blobs_dir] {
        let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{dir:?} should be 0700");
    }
    let mode = fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "log file should be 0600");
}

#[test]
fn blob_found_again_by_hash() {
    let paths = test_paths("blob");
    let store = JsonlStore::open(&paths).unwrap();
    let chat = ChatId::new();
    let sha = store.put_blob(&chat, b"hello blob").unwrap();
    let data = store.get_blob(&chat, &sha).unwrap();
    assert_eq!(data, b"hello blob");
}

#[test]
fn put_blob_overwrites_a_half_written_blob() {
    let paths = test_paths("blob-fix");
    let store = JsonlStore::open(&paths).unwrap();
    let chat = ChatId::new();
    store.create(&chat, notice("hi")).unwrap();

    let full = b"the complete blob payload";
    let sha = gakode_core::sha256_hex(full);
    let blobs_dir = paths.chats().join(chat.as_str()).join("blobs");
    fs::create_dir_all(&blobs_dir).unwrap();
    // Simulate a crash that left only a prefix of the blob on disk under its final name.
    fs::write(blobs_dir.join(&sha), &full[..5]).unwrap();
    assert_eq!(fs::read(blobs_dir.join(&sha)).unwrap(), full[..5]);

    let returned_sha = store.put_blob(&chat, full).unwrap();
    assert_eq!(returned_sha, sha);
    assert_eq!(store.get_blob(&chat, &sha).unwrap(), full);

    let leftovers: Vec<_> = fs::read_dir(&blobs_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "no temporary file should remain: {leftovers:?}"
    );
}

#[test]
fn rejects_non_plain_names() {
    let paths = test_paths("guard");
    let store = JsonlStore::open(&paths).unwrap();

    let escaping_chat = ChatId::from("../escape".to_string());
    assert!(store.create(&escaping_chat, notice("x")).is_err());

    let chat = ChatId::new();
    store.create(&chat, notice("ok")).unwrap();
    assert!(store.get_blob(&chat, "../../etc/passwd").is_err());
    assert!(store.get_blob(&chat, "").is_err());
}

#[test]
fn create_on_an_existing_chat_fails() {
    let paths = test_paths("create-twice");
    let store = JsonlStore::open(&paths).unwrap();
    let chat = ChatId::new();

    store.create(&chat, notice("first")).unwrap();
    let err = store.create(&chat, notice("second")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);

    // The failed second create must not have reset the sequence.
    let record = store.append(&chat, notice("third")).unwrap();
    assert_eq!(record.seq, 2);
}

#[test]
fn ten_thousand_records_read_back() {
    let paths = test_paths("many");
    let store = JsonlStore::open(&paths).unwrap();
    let chat = ChatId::new();
    store.create(&chat, notice("0")).unwrap();
    for i in 1..10_000u64 {
        store.append(&chat, notice(&i.to_string())).unwrap();
    }

    let records = store.read(&chat).unwrap();
    assert_eq!(records.len(), 10_000);
    assert_eq!(records.last().unwrap().seq, 10_000);
}

/// Cuts the log at every byte offset of its last record (including one landing inside a
/// multi-byte character), then reads, appends, and reads again. Each offset must either keep
/// the last record (when the cut left a complete, valid record, newline or not) or drop it as
/// torn (when the cut left an invalid fragment) -- and in both cases the following append must
/// succeed with the right sequence number and the file must stay readable afterwards.
#[test]
fn torn_tail_is_dropped_on_append_at_every_offset() {
    let r1 = LogRecord {
        v: 1,
        seq: 1,
        at: 0,
        body: notice("r1"),
    };
    // A multi-byte character ("日", 3 bytes in UTF-8) guarantees some cut offsets land inside it.
    let r2 = LogRecord {
        v: 1,
        seq: 2,
        at: 0,
        body: LogBody::Notice {
            text: "r2-日".to_string(),
        },
    };
    let line1 = serde_json::to_string(&r1).unwrap();
    let line2 = serde_json::to_string(&r2).unwrap();
    let full = format!("{line1}\n{line2}\n").into_bytes();
    let r2_start = line1.len() + 1;
    let r2_with_newline_len = full.len() - r2_start;
    let r2_json_len = line2.len();

    for offset in 0..=r2_with_newline_len {
        let paths = test_paths(&format!("byte-offset-{offset}"));
        let chat = ChatId::new();
        let chat_dir = paths.chats().join(chat.as_str());
        fs::create_dir_all(&chat_dir).unwrap();
        fs::write(chat_dir.join("log.jsonl"), &full[..r2_start + offset]).unwrap();

        let store = JsonlStore::open(&paths).unwrap();
        let r2_kept = offset >= r2_json_len;

        let before = store.read(&chat).unwrap();
        assert_eq!(
            before.len(),
            if r2_kept { 2 } else { 1 },
            "read before append, offset {offset}"
        );

        let expected_seq = if r2_kept { 3 } else { 2 };
        let appended = store.append(&chat, notice("r3")).unwrap();
        assert_eq!(appended.seq, expected_seq, "append seq, offset {offset}");

        let after = store.read(&chat).unwrap();
        assert_eq!(
            after.len(),
            before.len() + 1,
            "read after append, offset {offset}"
        );
        assert_eq!(
            after.last().unwrap().seq,
            expected_seq,
            "last seq, offset {offset}"
        );
        assert_eq!(after[0].seq, 1, "r1 always survives, offset {offset}");
    }
}
