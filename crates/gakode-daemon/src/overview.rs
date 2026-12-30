use crate::DaemonParts;
use gakode_contracts::{AttentionItem, ChatSummary, Overview, ProjectSummary, TermSummary};
use tokio::sync::watch;

fn build(
    projects: &[ProjectSummary],
    chats: &[ChatSummary],
    attention: &[AttentionItem],
    terminals: &[TermSummary],
) -> Overview {
    Overview {
        projects: projects.to_vec(),
        chats: chats.to_vec(),
        attention: attention.to_vec(),
        terminals: terminals.to_vec(),
    }
}

/// Merges the four source watchers into a single `Overview` watch channel. Because
/// `watch` only ever holds the latest value, a slow reader is skipped forward to the
/// newest merged state instead of queuing every intermediate update.
pub(crate) fn spawn(parts: &DaemonParts) -> watch::Receiver<Overview> {
    let mut projects_rx = parts.projects.watch();
    let mut chats_rx = parts.chats.watch();
    let mut attention_rx = parts.attention.watch();
    let mut terminals_rx = parts.terminals.watch_list();
    let initial = build(
        &projects_rx.borrow(),
        &chats_rx.borrow(),
        &attention_rx.borrow(),
        &terminals_rx.borrow(),
    );
    let (tx, rx) = watch::channel(initial);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                r = projects_rx.changed() => { if r.is_err() { break; } }
                r = chats_rx.changed() => { if r.is_err() { break; } }
                r = attention_rx.changed() => { if r.is_err() { break; } }
                r = terminals_rx.changed() => { if r.is_err() { break; } }
            }
            let overview = build(
                &projects_rx.borrow(),
                &chats_rx.borrow(),
                &attention_rx.borrow(),
                &terminals_rx.borrow(),
            );
            if tx.send(overview).is_err() {
                break;
            }
        }
    });
    rx
}
