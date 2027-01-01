use gakode_contracts::Catalog;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arg {
    None,
    Agent,
    Profile,
    Text,
    Path,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Builtin {
    pub name: &'static str,
    pub description: &'static str,
    pub arg: Arg,
    pub command: &'static str,
}

pub(crate) const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "agent",
        description: "Switch agent",
        arg: Arg::Agent,
        command: "chat.agent",
    },
    Builtin {
        name: "profile",
        description: "Switch profile",
        arg: Arg::Profile,
        command: "chat.profile",
    },
    Builtin {
        name: "rename",
        description: "Rename this chat",
        arg: Arg::Text,
        command: "chat.rename",
    },
    Builtin {
        name: "add-file",
        description: "Add a file to the prompt",
        arg: Arg::Path,
        command: "chat.add-file",
    },
    Builtin {
        name: "attach-image",
        description: "Attach an image",
        arg: Arg::Path,
        command: "chat.attach-image",
    },
    Builtin {
        name: "compact",
        description: "Compact this chat",
        arg: Arg::None,
        command: "chat.compact",
    },
    Builtin {
        name: "stop",
        description: "Stop the current turn",
        arg: Arg::None,
        command: "chat.stop",
    },
    Builtin {
        name: "new",
        description: "Start a new chat",
        arg: Arg::None,
        command: "chat.new",
    },
    Builtin {
        name: "find",
        description: "Find a chat",
        arg: Arg::None,
        command: "chat.find",
    },
    Builtin {
        name: "auto-edit",
        description: "Toggle automatic edits",
        arg: Arg::None,
        command: "chat.toggle-auto-edit",
    },
    Builtin {
        name: "allow-all",
        description: "Toggle allow all actions",
        arg: Arg::None,
        command: "chat.toggle-allow-all",
    },
    Builtin {
        name: "delete",
        description: "Delete this chat",
        arg: Arg::None,
        command: "chat.delete",
    },
];

pub(crate) fn builtin(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.name == name)
}

/// Mirrors `crates/gakode-chats/src/slash.rs::match_slash` (`^/[a-z0-9-]+(\s|$)`), kept as a
/// separate copy because the daemon-side grammar is not exposed to this crate.
fn match_slash(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let end = rest
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let name = &rest[..end];
    match rest[end..].chars().next() {
        None => Some((name, "")),
        Some(c) if c.is_whitespace() => Some((name, rest[end..].trim_start())),
        _ => None,
    }
}

/// A catalog command with the same name wins, so `run_builtin` never shadows a user command.
pub(crate) fn parse<'a>(text: &'a str, catalog: &Catalog) -> Option<(&'static Builtin, &'a str)> {
    let (name, rest) = match_slash(text)?;
    if catalog.commands.iter().any(|c| c.name == name) {
        return None;
    }
    Some((builtin(name)?, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::CommandInfo;
    use gakode_core::ChatId;
    use gakode_tui::{Handled, Harness};

    fn catalog_with(names: &[&str]) -> Catalog {
        Catalog {
            commands: names
                .iter()
                .map(|n| CommandInfo {
                    name: n.to_string(),
                    description: String::new(),
                })
                .collect(),
            ..Catalog::default()
        }
    }

    #[test]
    fn matches_name_and_rest() {
        assert_eq!(match_slash("/fix the bug"), Some(("fix", "the bug")));
        assert_eq!(match_slash("/fix"), Some(("fix", "")));
        assert_eq!(match_slash("/fix "), Some(("fix", "")));
    }

    #[test]
    fn rejects_non_commands() {
        assert_eq!(match_slash("not a command"), None);
        assert_eq!(match_slash("/Fix bug"), None);
        assert_eq!(match_slash("/"), None);
        assert_eq!(match_slash("/fix-it:now"), None);
    }

    #[test]
    fn parse_finds_a_builtin_and_its_rest() {
        let catalog = Catalog::default();
        let (b, rest) = parse("/stop now", &catalog).expect("builtin");
        assert_eq!(b.name, "stop");
        assert_eq!(rest, "now");
    }

    #[test]
    fn an_unknown_name_is_not_a_builtin() {
        let catalog = Catalog::default();
        assert!(parse("/fix bug", &catalog).is_none());
    }

    #[test]
    fn a_catalog_command_with_the_same_name_shadows_the_builtin() {
        let catalog = catalog_with(&["stop"]);
        assert!(parse("/stop", &catalog).is_none());
        assert!(parse("/rename", &catalog_with(&["rename"])).is_none());
    }

    #[test]
    fn a_catalog_command_with_a_different_name_does_not_shadow() {
        let catalog = catalog_with(&["fix"]);
        assert!(parse("/stop", &catalog).is_some());
    }

    #[test]
    fn every_builtin_command_id_is_handled_by_chatview_or_a_registered_global() {
        const GLOBAL_COMMAND_IDS: &[&str] = &["chat.new", "chat.find"];
        for b in BUILTINS {
            let mut harness =
                Harness::new(Box::new(crate::ChatView::new(ChatId::default())), 80, 24);
            let handled = harness.command(b.command);
            assert!(
                handled == Handled::Yes || GLOBAL_COMMAND_IDS.contains(&b.command),
                "command {} is neither handled by ChatView::command nor a registered global",
                b.command
            );
        }
    }
}
