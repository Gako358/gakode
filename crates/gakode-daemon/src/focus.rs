use gakode_contracts::ChatSummary;
use gakode_core::ChatId;
use std::collections::HashMap;
use std::sync::Mutex;

struct FocusEntry {
    chat: Option<ChatId>,
    active: bool,
}

/// Tracks each connected client's current `Focus` request so notifications can be
/// suppressed for the chat (or its root) the active client is looking at.
#[derive(Default)]
pub(crate) struct Focus {
    entries: Mutex<HashMap<u64, FocusEntry>>,
}

impl Focus {
    pub(crate) fn set(&self, client: u64, chat: Option<ChatId>, active: bool) {
        self.entries
            .lock()
            .unwrap()
            .insert(client, FocusEntry { chat, active });
    }

    pub(crate) fn clear(&self, client: u64) {
        self.entries.lock().unwrap().remove(&client);
    }

    pub(crate) fn suppresses(&self, chat: &ChatId, root: &ChatId) -> bool {
        self.entries
            .lock()
            .unwrap()
            .values()
            .any(|e| e.active && matches!(&e.chat, Some(c) if c == chat || c == root))
    }
}

/// Walks the chat list's `parent` links to find the root ancestor of `id`.
pub(crate) fn root_of(chats: &[ChatSummary], id: &ChatId) -> ChatId {
    let mut current = id.clone();
    for _ in 0..64 {
        let parent = chats
            .iter()
            .find(|c| c.id == current)
            .and_then(|c| c.parent.clone());
        match parent {
            Some(parent) => current = parent,
            None => break,
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, parent: Option<&str>) -> ChatSummary {
        let mut c = gakode_contracts::testing::chat_summary(id, gakode_contracts::ChatState::Idle);
        c.parent = parent.map(ChatId::from);
        c
    }

    #[test]
    fn root_of_walks_parent_chain() {
        let chats = vec![chat("c-sub", Some("c-root")), chat("c-root", None)];
        assert_eq!(
            root_of(&chats, &ChatId::from("c-sub")),
            ChatId::from("c-root")
        );
        assert_eq!(
            root_of(&chats, &ChatId::from("c-root")),
            ChatId::from("c-root")
        );
    }

    #[test]
    fn suppresses_exact_chat() {
        let focus = Focus::default();
        focus.set(1, Some(ChatId::from("c-1")), true);
        assert!(focus.suppresses(&ChatId::from("c-1"), &ChatId::from("c-1")));
        assert!(!focus.suppresses(&ChatId::from("c-2"), &ChatId::from("c-2")));
    }

    #[test]
    fn suppresses_when_inactive_is_false() {
        let focus = Focus::default();
        focus.set(1, Some(ChatId::from("c-1")), false);
        assert!(!focus.suppresses(&ChatId::from("c-1"), &ChatId::from("c-1")));
    }
}
