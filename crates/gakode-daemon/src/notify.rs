use crate::dispatch::is_running;
use crate::focus::root_of;
use crate::shared::Shared;
use gakode_contracts::{AttentionBody, AttentionItem, ChatState, ChatSummary};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationKind {
    Approval,
    Question,
    Finished,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Notification {
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
}

/// The seam between chat and attention state and the desktop notification bus.
/// Production code uses `ZbusNotifier`; tests inject their own implementation so
/// they never touch a real D-Bus session.
pub trait Notifier: Send + Sync {
    fn notify(&self, note: Notification);
}

pub(crate) struct ZbusNotifier;

impl ZbusNotifier {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl Notifier for ZbusNotifier {
    fn notify(&self, note: Notification) {
        tokio::spawn(async move {
            let result: zbus::Result<()> = async {
                let conn = zbus::Connection::session().await?;
                conn.call_method(
                    Some("org.freedesktop.Notifications"),
                    "/org/freedesktop/Notifications",
                    Some("org.freedesktop.Notifications"),
                    "Notify",
                    &(
                        "gakode",
                        0u32,
                        "",
                        note.title.as_str(),
                        note.body.as_str(),
                        Vec::<String>::new(),
                        std::collections::HashMap::<String, zbus::zvariant::Value>::new(),
                        5000i32,
                    ),
                )
                .await?;
                Ok(())
            }
            .await;
            if let Err(err) = result {
                tracing::warn!(%err, "desktop notification failed");
            }
        });
    }
}

/// Matches the millisecond-since-epoch convention `gakode_contracts::testing`'s
/// `MemoryStore` uses for `LogRecord::at`, which `ChatSummary::turn_started` and
/// `updated` also follow.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn spawn(shared: Arc<Shared>, notifier: Arc<dyn Notifier>) -> JoinHandle<()> {
    tokio::spawn(run(shared, notifier))
}

async fn run(shared: Arc<Shared>, notifier: Arc<dyn Notifier>) {
    let mut chats_rx = shared.parts.chats.watch();
    let mut attention_rx = shared.parts.attention.watch();
    let mut prev_chats = chats_rx.borrow().clone();
    let mut seen: HashSet<_> = attention_rx.borrow().iter().map(|a| a.id.clone()).collect();
    loop {
        tokio::select! {
            r = chats_rx.changed() => {
                if r.is_err() { break; }
                let cur = chats_rx.borrow().clone();
                handle_chats(&shared, &notifier, &prev_chats, &cur);
                prev_chats = cur;
            }
            r = attention_rx.changed() => {
                if r.is_err() { break; }
                let cur = attention_rx.borrow().clone();
                for item in cur.iter() {
                    if seen.insert(item.id.clone()) {
                        handle_attention(&shared, &notifier, item);
                    }
                }
                let ids: HashSet<_> = cur.iter().map(|a| a.id.clone()).collect();
                seen.retain(|id| ids.contains(id));
            }
        }
    }
}

fn handle_attention(shared: &Arc<Shared>, notifier: &Arc<dyn Notifier>, item: &AttentionItem) {
    let settings = shared.parts.settings.current();
    let cfg = &settings.config.notifications;
    let (enabled, kind, title, body) = match &item.body {
        AttentionBody::Approval { tool, .. } => (
            cfg.approval,
            NotificationKind::Approval,
            "Approval needed".to_string(),
            format!("{} wants to run {tool}", item.agent),
        ),
        AttentionBody::Question { question, .. } => (
            cfg.question,
            NotificationKind::Question,
            "Question".to_string(),
            question.clone(),
        ),
    };
    if !enabled || shared.focus.suppresses(&item.chat, &item.root_chat) {
        return;
    }
    notifier.notify(Notification { kind, title, body });
}

fn handle_chats(
    shared: &Arc<Shared>,
    notifier: &Arc<dyn Notifier>,
    prev: &[ChatSummary],
    cur: &[ChatSummary],
) {
    let settings = shared.parts.settings.current();
    let cfg = &settings.config.notifications;
    for c in cur {
        let Some(before) = prev.iter().find(|p| p.id == c.id) else {
            continue;
        };
        if is_running(&before.state)
            && !is_running(&c.state)
            && shared.quiet_chats.lock().unwrap().remove(&c.id)
        {
            continue;
        }
        let root = root_of(cur, &c.id);
        if matches!(c.state, ChatState::Failed { .. })
            && !matches!(before.state, ChatState::Failed { .. })
        {
            if !cfg.failed || shared.focus.suppresses(&c.id, &root) {
                continue;
            }
            let message = match &c.state {
                ChatState::Failed { message } => message.clone(),
                _ => String::new(),
            };
            notifier.notify(Notification {
                kind: NotificationKind::Failed,
                title: "Failed".to_string(),
                body: format!("{}: {message}", c.title),
            });
        } else if matches!(c.state, ChatState::Idle)
            && !matches!(
                before.state,
                ChatState::Idle
                    | ChatState::Failed { .. }
                    | ChatState::Interrupted
                    | ChatState::Starting
            )
        {
            let min_turn_ms = cfg.min_turn_seconds as u64 * 1000;
            let long_enough = before
                .turn_started
                .is_none_or(|t| now_ms().saturating_sub(t) >= min_turn_ms);
            if !cfg.finished || !long_enough || shared.focus.suppresses(&c.id, &root) {
                continue;
            }
            notifier.notify(Notification {
                kind: NotificationKind::Finished,
                title: "Finished".to_string(),
                body: c.title.clone(),
            });
        }
    }
}
