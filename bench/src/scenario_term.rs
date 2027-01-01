use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use gakode_contracts::{TermEffect, TermKind, TermOpen, Terminals};
use gakode_term::TermService;

use crate::harness::{Measurement, ns};

const SEQ_LINES: u32 = 200_000;

fn bench_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Ok(path) = std::env::var("PATH") {
        env.insert("PATH".to_string(), path);
    }
    env
}

fn scratch_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gakode-bench-term-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

async fn open_seq(service: &TermService) -> gakode_core::TermId {
    service
        .open(
            TermOpen {
                project: None,
                cwd: scratch_dir(),
                kind: TermKind::Command {
                    argv: vec!["seq".to_string(), "1".to_string(), SEQ_LINES.to_string()],
                },
                title: None,
                cols: 80,
                rows: 24,
            },
            bench_env(),
        )
        .await
        .expect("open seq terminal")
}

async fn wait_for_exit(service: &TermService, id: &gakode_core::TermId) {
    let mut effects = Terminals::side_effects(service);
    loop {
        match effects.recv().await {
            Ok(TermEffect::Exited { term, .. }) if &term == id => return,
            Ok(_) => continue,
            Err(_) => return,
        }
    }
}

/// Opens a `TermService` terminal (gakode-term) running `seq`, which writes many lines
/// fast enough to keep `spawn_reader`'s `bump_revision` busy, and waits for it to exit
/// with nobody ever reading `frame()` (today's code still does the same rebuild work
/// regardless of whether anyone watches, per the plan's "Current behaviour" table).
pub fn unwatched(runtime: &tokio::runtime::Runtime) -> Measurement {
    runtime.block_on(async {
        let service = TermService::new();
        let id = open_seq(&service).await;
        let start = Instant::now();
        wait_for_exit(&service, &id).await;
        let elapsed = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        Terminals::close(&*service, &id).await.expect("close");
        ns(elapsed)
    })
}

/// Like `unwatched`, but a second task keeps polling `revision()`/`frame()` until the
/// terminal exits, mirroring a client that keeps the screen on display.
pub fn watched(runtime: &tokio::runtime::Runtime) -> Measurement {
    runtime.block_on(async {
        let service = TermService::new();
        let id = open_seq(&service).await;

        let watcher_service: Arc<TermService> = service.clone();
        let watcher_id = id.clone();
        let watcher = tokio::spawn(async move {
            let Ok(mut rev) = Terminals::revision(&*watcher_service, &watcher_id) else {
                return;
            };
            loop {
                let Ok(frame) = Terminals::frame(&*watcher_service, &watcher_id, None) else {
                    return;
                };
                std::hint::black_box(frame);
                if rev.changed().await.is_err() {
                    return;
                }
            }
        });

        let start = Instant::now();
        wait_for_exit(&service, &id).await;
        let elapsed = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        watcher.abort();
        Terminals::close(&*service, &id).await.expect("close");
        ns(elapsed)
    })
}
