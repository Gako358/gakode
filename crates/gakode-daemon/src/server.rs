use crate::DaemonParts;
use crate::error::DaemonError;
use crate::notify::Notifier;
use crate::overview;
use crate::session;
use crate::shared::Shared;
use gakode_contracts::{Push, ServerFrame, TermEffect};
use gakode_core::{Paths, TermId};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::UnixListener;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

struct LockGuard {
    // Held for the daemon's lifetime; the OS releases the flock when this file
    // descriptor closes (on drop), even if the process is killed, so there is
    // no stale-PID window to race.
    _file: File,
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_lock(paths: &Paths) -> Result<LockGuard, DaemonError> {
    let lock_path = paths.runtime_dir.join("daemon.lock");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(DaemonError::AlreadyRunning),
        Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
    }
    file.set_len(0)?;
    let _ = writeln!(file, "{}", std::process::id());
    Ok(LockGuard {
        _file: file,
        path: lock_path,
    })
}

/// Binds the socket under a private temporary name, chmods it to 0600, then
/// atomically renames it into place, so it is never reachable under the final
/// `daemon.sock` name with any wider permissions (no bind-then-chmod window).
fn bind_socket(paths: &Paths) -> Result<UnixListener, DaemonError> {
    let socket_path = paths.socket();
    let _ = fs::remove_file(&socket_path);
    let tmp_path = paths
        .runtime_dir
        .join(format!("daemon.sock.tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp_path);
    let listener = UnixListener::bind(&tmp_path)?;
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp_path, &socket_path)?;
    Ok(listener)
}

pub(crate) async fn serve(
    paths: Paths,
    parts: DaemonParts,
    shutdown: CancellationToken,
    notifier: Arc<dyn Notifier>,
) -> Result<(), DaemonError> {
    paths.ensure()?;
    let _lock = acquire_lock(&paths)?;
    let socket_path = paths.socket();
    let listener = bind_socket(&paths)?;
    let own_uid = session::self_uid()?;

    let overview_rx = overview::spawn(&parts);
    let shared = Shared::new(parts, overview_rx, shutdown.clone());
    crate::notify::spawn(shared.clone(), notifier);
    tokio::spawn(run_side_effects(shared.clone()));

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let shared = shared.clone();
                        tokio::spawn(async move { session::handle(shared, stream, own_uid).await; });
                    }
                    Err(_) => continue,
                }
            }
        }
    }

    shared.parts.chats.shutdown().await;
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(75),
        shared.parts.projects.shutdown(),
    )
    .await;
    shared.parts.terminals.shutdown().await;
    let _ = fs::remove_file(&socket_path);
    Ok(())
}

async fn run_side_effects(shared: Arc<Shared>) {
    let mut rx = shared.parts.terminals.side_effects();
    loop {
        match rx.recv().await {
            Ok(TermEffect::Bell { term }) => {
                broadcast_term(&shared, &term, Push::Bell { term: term.clone() })
            }
            Ok(TermEffect::Exited { term, code }) => {
                broadcast_term(
                    &shared,
                    &term,
                    Push::TermExited {
                        term: term.clone(),
                        code,
                    },
                );
                shared.forget_term(&term);
            }
            Ok(TermEffect::Clipboard { term, text }) => send_clipboard(&shared, &term, text),
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Pushes `push` to every client currently watching `term`. Never awaits a
/// client's socket (see `ClientWriter::push`), so one client that stopped
/// reading cannot delay this for any other client.
fn broadcast_term(shared: &Arc<Shared>, term: &TermId, push: Push) {
    let writers = {
        let watchers = shared.term_watchers.lock().unwrap();
        let clients = shared.clients.lock().unwrap();
        watchers
            .get(term)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| clients.get(id).cloned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    for writer in writers {
        writer.push(ServerFrame::Push { push: push.clone() });
    }
}

/// Pushes a clipboard update only to the client that last sent input on
/// `term`. Never awaits that client's socket either, for the same reason.
fn send_clipboard(shared: &Arc<Shared>, term: &TermId, text: String) {
    let writer = {
        let last_input = shared.term_last_input.lock().unwrap();
        let clients = shared.clients.lock().unwrap();
        last_input.get(term).and_then(|id| clients.get(id).cloned())
    };
    if let Some(writer) = writer {
        writer.push(ServerFrame::Push {
            push: Push::Clipboard { text },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{OUTGOING_CAPACITY, notify_all};
    use crate::shared::Shared;
    use gakode_contracts::testing::{
        FakeAttention, FakeChats, FakeModel, FakeProjects, FakeRegistry, FakeTerminals,
        test_settings,
    };
    use gakode_contracts::{
        EngineKind, ModelInfo, NoticeLevel, WorkerError, WorkerReady, WorkerRequest, WorkerResponse,
    };
    use gakode_core::config::ModelRef;
    use gakode_core::read_frame;
    use std::collections::HashSet;
    use std::time::Duration;
    use tokio::net::UnixStream;

    fn test_parts() -> DaemonParts {
        let settings = test_settings(serde_json::json!({}), vec![]);
        let registry = FakeRegistry::new(
            ModelInfo {
                model: ModelRef {
                    provider: "test".to_string(),
                    model: "test".to_string(),
                },
                engine: EngineKind::Native,
                context_tokens: None,
                max_output_tokens: 1000,
                price: None,
                images: false,
            },
            FakeModel::new(vec![]),
        );
        let ready = WorkerReady {
            protocol: 1,
            tools: vec![],
            mcp: vec![],
            agents_md: vec![],
        };
        let projects = FakeProjects::new(
            ready,
            |_req: &WorkerRequest| -> Result<WorkerResponse, WorkerError> {
                Err(WorkerError::Invalid {
                    message: "unused".into(),
                })
            },
        );
        DaemonParts {
            settings,
            models: registry,
            projects,
            chats: FakeChats::new(),
            attention: FakeAttention::new(),
            terminals: FakeTerminals::new(),
        }
    }

    async fn test_shared() -> Arc<Shared> {
        let parts = test_parts();
        let overview_rx = overview::spawn(&parts);
        Shared::new(parts, overview_rx, CancellationToken::new())
    }

    /// Connects a `ClientWriter` to one half of a socket pair and registers it
    /// under `id`, returning both the writer and the other half (for the test
    /// to read from, or to leave unread to simulate a stuck client).
    async fn add_client(shared: &Arc<Shared>, id: u64) -> (Arc<session::ClientWriter>, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        let (_, write_half) = a.into_split();
        let writer = session::ClientWriter::spawn(write_half);
        shared.clients.lock().unwrap().insert(id, writer.clone());
        (writer, b)
    }

    /// Stalls `writer`'s own writer task on a genuine OS-level blocked write
    /// (the peer never reads), then fills its bounded queue past capacity with
    /// cheap filler frames. After this, any further `push` must be dropped
    /// immediately and any further reliable `send` would hang forever: exactly
    /// the condition a sequential, per-client-blocking implementation of
    /// `notify_all`/`broadcast_term`/`send_clipboard` would stall on.
    fn jam(writer: &session::ClientWriter, term: &TermId) {
        assert!(writer.push(ServerFrame::Push {
            push: Push::Clipboard {
                text: "x".repeat(4_000_000)
            }
        }));
        for _ in 0..(OUTGOING_CAPACITY + 10) {
            writer.push(ServerFrame::Push {
                push: Push::Bell { term: term.clone() },
            });
        }
    }

    #[tokio::test]
    async fn notify_all_does_not_block_on_a_stuck_client() {
        let shared = test_shared().await;
        let term = TermId::from("m-1");
        let (stuck_writer, _stuck) = add_client(&shared, 1).await; // never read from this
        let (_, mut fine) = add_client(&shared, 2).await;
        jam(&stuck_writer, &term);

        notify_all(&shared, NoticeLevel::Warn, "reload failed");

        let frame = tokio::time::timeout(
            Duration::from_secs(5),
            read_frame::<ServerFrame, _>(&mut fine),
        )
        .await
        .expect("the other client must still receive the notice promptly")
        .unwrap()
        .unwrap();
        match frame {
            ServerFrame::Push {
                push:
                    Push::Notice {
                        level: NoticeLevel::Warn,
                        text,
                    },
            } => {
                assert_eq!(text, "reload failed")
            }
            other => panic!("expected a Notice push, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn broadcast_term_does_not_block_on_a_stuck_watcher() {
        let shared = test_shared().await;
        let term = TermId::from("m-1");
        let (stuck_writer, _stuck) = add_client(&shared, 1).await;
        let (_, mut fine) = add_client(&shared, 2).await;
        shared
            .term_watchers
            .lock()
            .unwrap()
            .insert(term.clone(), HashSet::from([1, 2]));
        jam(&stuck_writer, &term);

        broadcast_term(&shared, &term, Push::Bell { term: term.clone() });

        let frame = tokio::time::timeout(
            Duration::from_secs(5),
            read_frame::<ServerFrame, _>(&mut fine),
        )
        .await
        .expect("the other watcher must still receive a bell promptly")
        .unwrap()
        .unwrap();
        assert!(matches!(
            frame,
            ServerFrame::Push {
                push: Push::Bell { .. }
            }
        ));
    }

    #[tokio::test]
    async fn send_clipboard_does_not_block_when_the_target_is_stuck() {
        let shared = test_shared().await;
        let term = TermId::from("m-1");
        let (stuck_writer, _stuck) = add_client(&shared, 1).await;
        shared
            .term_last_input
            .lock()
            .unwrap()
            .insert(term.clone(), 1);
        jam(&stuck_writer, &term);

        // Must return at once even though the target's queue is already full;
        // there is no other client to prove delivery to here, only that the
        // call itself is non-blocking (a `tokio::test` would otherwise hang).
        send_clipboard(&shared, &term, "ignored".to_string());
    }

    #[tokio::test]
    async fn term_exited_forgets_the_term_so_a_later_resize_has_no_leader() {
        let shared = test_shared().await;
        let term = TermId::from("m-1");
        shared
            .term_watchers
            .lock()
            .unwrap()
            .insert(term.clone(), HashSet::from([1]));
        shared
            .term_last_input
            .lock()
            .unwrap()
            .insert(term.clone(), 1);
        shared.term_size.lock().unwrap().watch(&term, 1, 80, 24);

        broadcast_term(
            &shared,
            &term,
            Push::TermExited {
                term: term.clone(),
                code: Some(0),
            },
        );
        shared.forget_term(&term);

        assert!(shared.term_watchers.lock().unwrap().get(&term).is_none());
        assert!(shared.term_last_input.lock().unwrap().get(&term).is_none());
        // A fresh watch now leads again, proving the old leader was cleared.
        assert_eq!(
            shared.term_size.lock().unwrap().watch(&term, 2, 70, 20),
            Some((70, 20))
        );
    }
}
