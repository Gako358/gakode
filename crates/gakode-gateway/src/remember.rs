use crate::decision::{command_arg, is_remember_exact};
use gakode_core::ChatId;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Mutex;

pub(crate) struct RememberedStore {
    entries: Mutex<HashSet<(ChatId, String, Option<String>)>>,
}

impl RememberedStore {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashSet::new()),
        }
    }

    pub fn remember(&self, root_chat: &ChatId, tool: &str, args: &Value) {
        self.entries
            .lock()
            .unwrap()
            .insert(key(root_chat, tool, args));
    }

    pub fn contains(&self, root_chat: &ChatId, tool: &str, args: &Value) -> bool {
        self.entries
            .lock()
            .unwrap()
            .contains(&key(root_chat, tool, args))
    }
}

fn key(root_chat: &ChatId, tool: &str, args: &Value) -> (ChatId, String, Option<String>) {
    let command = if is_remember_exact(tool) {
        command_arg(args)
    } else {
        None
    };
    (root_chat.clone(), tool.to_string(), command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_by_tool_name_for_ordinary_tools() {
        let store = RememberedStore::new();
        let chat = ChatId::from("c-1");
        store.remember(
            &chat,
            "gakode__write_file",
            &serde_json::json!({"path": "a"}),
        );
        assert!(store.contains(
            &chat,
            "gakode__write_file",
            &serde_json::json!({"path": "b"})
        ));
    }

    #[test]
    fn remembers_shell_command_only_for_the_exact_command() {
        let store = RememberedStore::new();
        let chat = ChatId::from("c-1");
        store.remember(
            &chat,
            "gakode__shell_command",
            &serde_json::json!({"command": "ls"}),
        );
        assert!(store.contains(
            &chat,
            "gakode__shell_command",
            &serde_json::json!({"command": "ls"})
        ));
        assert!(!store.contains(
            &chat,
            "gakode__shell_command",
            &serde_json::json!({"command": "pwd"})
        ));
    }

    #[test]
    fn remembering_is_scoped_to_the_root_chat() {
        let store = RememberedStore::new();
        let a = ChatId::from("c-1");
        let b = ChatId::from("c-2");
        store.remember(&a, "gakode__write_file", &serde_json::json!({}));
        assert!(!store.contains(&b, "gakode__write_file", &serde_json::json!({})));
    }
}
