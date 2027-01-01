use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use gakode_contracts::{ChatStore, EngineKind, LogBody};
use gakode_core::{ChatId, Paths, ProjectId, TurnId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::time::Instant;

use crate::args::Args;
use crate::harness::{Measurement, kib, read_vm_rss_kib};

const MANY_CHATS: usize = 200;
const RECORDS_PER_CHAT: usize = 30;

fn unique_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gakode-bench-proc-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    for sub in ["config/gakode", "state/gakode", "run/gakode"] {
        std::fs::create_dir_all(dir.join(sub)).expect("create xdg dir");
    }
    dir
}

/// A minimal but complete `config.json`: empty agent/skill/command directories (so
/// `load_settings` never has to scan a real directory) and the provider/model/profile
/// shape the daemon's settings loader requires, matching `gakode/tests/support`'s own
/// fixture config.
fn write_config(root: &Path, assets: &Path) {
    let body = serde_json::json!({
        "schemaVersion": 1,
        "defaultAgent": "lead",
        "defaultProfile": "private",
        "agentsFile": assets.join("AGENTS.md"),
        "agentsFileJailed": assets.join("AGENTS-jail.md"),
        "agentsFileUnjailed": assets.join("AGENTS-unjailed.md"),
        "agentsDirs": [assets.join("agents")],
        "skillsDirs": [assets.join("skills")],
        "commandsDirs": [],
        "reviewStandardsFile": null,
        "worker": null,
        "jail": {"enable": false, "launcher": ""},
        "providers": {
            "bench": {"kind": "anthropic", "baseUrl": "http://127.0.0.1:1", "apiKeyFile": null}
        },
        "models": {
            "bench/bench-model": {
                "contextTokens": 200000, "maxOutputTokens": 4096, "price": null, "variants": {}
            }
        },
        "profiles": {
            "private": {"default": {"model": "bench/bench-model", "variant": null}, "agents": {}, "extraModels": []}
        },
        "approval": {"byDefault": "allow", "deny": {}, "ask": {}, "allow": {}},
        "hooks": {},
        "mcp": {},
        "projects": {"discover": [], "settings": {}},
        "notifications": {"approval": false, "question": false, "finished": false, "failed": false, "minTurnSeconds": 20},
        "keys": {"terminalLeader": "C-SPC"},
        "limits": {"maxParallelAgents": 64, "toolOutputBytes": 50000}
    });
    std::fs::write(
        root.join("config/gakode/config.json"),
        serde_json::to_vec_pretty(&body).expect("serialize config"),
    )
    .expect("write config.json");
}

fn write_credentials(root: &Path) {
    let body = serde_json::json!({"version": 1, "providers": {}});
    std::fs::write(
        root.join("state/gakode/credentials.json"),
        serde_json::to_vec_pretty(&body).expect("serialize credentials"),
    )
    .expect("write credentials.json");
}

fn paths_for(root: &Path) -> Paths {
    Paths {
        config_file: root.join("config/gakode/config.json"),
        state_dir: root.join("state/gakode"),
        runtime_dir: root.join("run/gakode"),
    }
}

/// Seeds `count` chats with `RECORDS_PER_CHAT` message records each through the real
/// `JsonlStore` (gakode-store), so `daemon_many_chats` measures recovering chats that
/// actually have history and blobs on disk, per AC5.
fn seed_chats(paths: &Paths, count: usize) {
    let store = gakode_store::JsonlStore::open(paths).expect("open store");
    for n in 0..count {
        let chat = ChatId::new();
        let root = paths.state_dir.clone();
        store
            .create(
                &chat,
                LogBody::ChatCreated {
                    project: ProjectId::from_root(&root),
                    root,
                    agent: "lead".to_string(),
                    profile: "private".to_string(),
                    engine: EngineKind::Native,
                    parent: None,
                    title: format!("seeded chat {n}"),
                },
            )
            .expect("create seeded chat");
        for i in 0..RECORDS_PER_CHAT {
            store
                .append(
                    &chat,
                    LogBody::Message {
                        turn: TurnId::new(),
                        message: gakode_contracts::Message {
                            role: if i.is_multiple_of(2) {
                                gakode_contracts::Role::User
                            } else {
                                gakode_contracts::Role::Assistant
                            },
                            parts: vec![gakode_contracts::Part::Text {
                                text: format!("seeded message {i} of chat {n}"),
                            }],
                        },
                    },
                )
                .expect("append seeded record");
        }
    }
}

fn xdg_envs(root: &Path) -> [(&'static str, PathBuf); 3] {
    [
        ("XDG_CONFIG_HOME", root.join("config")),
        ("XDG_STATE_HOME", root.join("state")),
        ("XDG_RUNTIME_DIR", root.join("run")),
    ]
}

async fn wait_for_socket(socket: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !socket.exists() {
        if Instant::now() >= deadline {
            panic!("daemon socket {} did not appear in time", socket.display());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
}

async fn connect_with_retry(paths: &Paths, timeout: Duration) -> gakode_tui::Client {
    let deadline = Instant::now() + timeout;
    loop {
        match gakode_tui::Client::connect(paths).await {
            Ok(client) => return client,
            Err(gakode_tui::ClientError::NotRunning) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(err) => panic!("connect to bench daemon failed: {err}"),
        }
    }
}

/// Starts the real `gakode daemon` binary at `args.gakode` in a fresh XDG sandbox, waits
/// for the handshake to succeed, and reads its `VmRSS` from `/proc` (daemon_start,
/// daemon_many_chats).
async fn run_daemon(args: &Args, seed: usize) -> u64 {
    let root = unique_root("daemon");
    write_config(&root, &args.assets);
    write_credentials(&root);
    let paths = paths_for(&root);
    if seed > 0 {
        seed_chats(&paths, seed);
    }

    let mut child = Command::new(&args.gakode)
        .arg("daemon")
        .envs(xdg_envs(&root))
        .env("GAKODE_LOG", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn gakode daemon");
    let pid = child.id().expect("daemon pid");

    wait_for_socket(&paths.socket(), Duration::from_secs(15)).await;
    let client = connect_with_retry(&paths, Duration::from_secs(15)).await;
    let _ = client
        .request(gakode_contracts::ClientRequest::WatchOverview)
        .await;

    let rss = read_vm_rss_kib(pid);

    let _ = child.kill().await;
    let _ = child.wait().await;
    let _ = std::fs::remove_dir_all(&root);
    rss
}

pub fn daemon_start(runtime: &tokio::runtime::Runtime, args: &Args) -> Measurement {
    kib(runtime.block_on(run_daemon(args, 0)))
}

pub fn daemon_many_chats(runtime: &tokio::runtime::Runtime, args: &Args) -> Measurement {
    kib(runtime.block_on(run_daemon(args, MANY_CHATS)))
}

async fn write_frame_to(child: &mut Child, value: &impl serde::Serialize) {
    let stdin = child.stdin.as_mut().expect("worker stdin");
    let body = serde_json::to_vec(value).expect("serialize init frame");
    stdin
        .write_all(&(body.len() as u32).to_be_bytes())
        .await
        .expect("write frame length");
    stdin.write_all(&body).await.expect("write frame body");
    stdin.flush().await.expect("flush worker stdin");
}

async fn read_frame_from(child: &mut Child) {
    let stdout = child.stdout.as_mut().expect("worker stdout");
    let mut len_buf = [0u8; 4];
    stdout
        .read_exact(&mut len_buf)
        .await
        .expect("read frame length");
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).await.expect("read frame body");
    let _: serde_json::Value = serde_json::from_slice(&body).expect("parse worker frame");
}

/// Starts the real `gakode-worker` binary at `args.worker`, speaks the same length-prefixed
/// `ToWorker`/`FromWorker` protocol `gakode-worker::serve` reads (gakode-contracts'
/// `worker.rs`), waits for `Ready`, and reads its `VmRSS` from `/proc`.
pub fn worker_start(runtime: &tokio::runtime::Runtime, args: &Args) -> Measurement {
    kib(runtime.block_on(async {
        let root = unique_root("worker");
        let mut child = Command::new(&args.worker)
            .env("GAKODE_LOG", "error")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn gakode-worker");
        let pid = child.id().expect("worker pid");

        let init = serde_json::json!({
            "type": "init",
            "init": {
                "protocol": gakode_contracts::PROTOCOL,
                "project": gakode_core::ProjectId::from_root(&root),
                "root": root,
                "jailed": false,
                "hooks": {},
                "mcp": {},
                "output_bytes": 50_000
            }
        });
        write_frame_to(&mut child, &init).await;
        read_frame_from(&mut child).await;

        let rss = read_vm_rss_kib(pid);

        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = std::fs::remove_dir_all(&root);
        rss
    }))
}
