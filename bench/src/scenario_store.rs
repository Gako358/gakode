use std::hint::black_box;

use gakode_contracts::{ChatStore, EngineKind, LogBody, Message, Part, Role};
use gakode_core::{ChatId, Paths, TurnId};

use crate::harness::{Measurement, ns, timed_ns};

const SEEDED_RECORDS: usize = 500;
const APPEND_RECORDS: usize = 500;
const READ_ROUNDS: usize = 50;

fn unique_root(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gakode-bench-store-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp store dir");
    dir
}

fn message_body(i: usize) -> LogBody {
    LogBody::Message {
        turn: TurnId::new(),
        message: Message {
            role: if i.is_multiple_of(2) {
                Role::User
            } else {
                Role::Assistant
            },
            parts: vec![Part::Text {
                text: format!("message number {i}, a typical short chat turn of text"),
            }],
        },
    }
}

/// Opens a fresh `JsonlStore` (gakode-store) with one chat already seeded with
/// `SEEDED_RECORDS`, so `store_read` has real content to parse back.
fn seeded_store(name: &str) -> (std::sync::Arc<gakode_store::JsonlStore>, ChatId) {
    let dir = unique_root(name);
    let paths = Paths {
        config_file: dir.join("config.json"),
        state_dir: dir.clone(),
        runtime_dir: dir.clone(),
    };
    paths.ensure().expect("ensure store dirs");
    let store = gakode_store::JsonlStore::open(&paths).expect("open JsonlStore");
    let chat = ChatId::new();
    store
        .create(
            &chat,
            LogBody::ChatCreated {
                project: gakode_core::ProjectId::from_root(&dir),
                root: dir.clone(),
                agent: "lead".to_string(),
                profile: "private".to_string(),
                engine: EngineKind::Native,
                parent: None,
                title: "bench".to_string(),
            },
        )
        .expect("create chat");
    for i in 0..SEEDED_RECORDS {
        store.append(&chat, message_body(i)).expect("seed append");
    }
    (store, chat)
}

pub fn append() -> Measurement {
    let (store, chat) = seeded_store("append");
    let (_, elapsed) = timed_ns(|| {
        for i in 0..APPEND_RECORDS {
            black_box(
                store
                    .append(&chat, message_body(SEEDED_RECORDS + i))
                    .expect("append"),
            );
        }
    });
    ns(elapsed)
}

pub fn read() -> Measurement {
    let (store, chat) = seeded_store("read");
    let (_, elapsed) = timed_ns(|| {
        for _ in 0..READ_ROUNDS {
            black_box(store.read(&chat).expect("read")).len();
        }
    });
    ns(elapsed)
}
