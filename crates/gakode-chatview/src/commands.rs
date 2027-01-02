use serde_json::Value;

use gakode_contracts::{AgentMode, ClientRequest, NewChat, NoticeLevel};
use gakode_core::ChatId;
use gakode_tui::{Action, Cx, PickItem, Place, Then, View, ViewSpec};

use crate::view::ChatView;

/// Shown instead of silently doing nothing when a command needs a project and there is none
/// (the Overview has no project).
fn warn_no_project(cx: &mut Cx) {
    cx.act(Action::Notice {
        level: NoticeLevel::Warn,
        text: "No project selected: SPC p p to switch, SPC p r to add one".into(),
    });
}

pub const BINDINGS: &[(&str, &str, &str)] = &[
    ("e e", "Open last chat", "chat.open-last-or-new"),
    ("e n", "New chat", "chat.new"),
    ("e g", "New lead chat (github)", "chat.new-lead-github"),
    ("e p", "Pick agent (private)", "chat.pick-agent-private"),
    ("e q", "Stop turn", "chat.stop"),
    ("e w", "Toggle chat window", "chat.toggle-window"),
    ("e f", "Find chat", "chat.find"),
    ("e r", "Rename chat", "chat.rename"),
    ("e c", "Compact chat", "chat.compact"),
    ("e k", "Delete chat", "chat.delete"),
    ("e K", "Delete and start new", "chat.delete-and-new"),
    ("e m", "Profile", "chat.profile"),
    ("e a", "Agent", "chat.agent"),
    ("e A", "Next agent", "chat.next-agent"),
    ("e t", "Automatic edits", "chat.toggle-auto-edit"),
    ("e T", "Allow all actions", "chat.toggle-allow-all"),
    ("e @", "Add file to prompt", "chat.add-file"),
    ("e i", "Attach image", "chat.attach-image"),
    ("e v", "Paste clipboard image", "chat.paste-image"),
    ("e x", "Remove image", "chat.remove-image"),
    ("e y", "Approve all", "chat.approve-all"),
    ("e Y", "Approve and remember", "chat.approve-and-remember"),
    ("e j", "Reject next", "chat.reject-next"),
    ("e u", "Edit queued prompt", "chat.edit-queued"),
    ("e d", "Remove queued prompt", "chat.remove-queued"),
    ("e l", "Toggle task list", "chat.toggle-tasks"),
];

// ViewFactory is a plain fn pointer; a malformed or missing "chat" argument falls back to a
// fresh id rather than panicking, since Open actions built by this crate always supply one.
pub fn chat_factory(arg: &Value) -> Box<dyn View> {
    let chat = arg
        .get("chat")
        .cloned()
        .and_then(|v| serde_json::from_value::<ChatId>(v).ok())
        .unwrap_or_default();
    Box::new(ChatView::new(chat))
}

fn project_chats<'a>(cx: &'a Cx) -> Vec<&'a gakode_contracts::ChatSummary> {
    let project = cx.project();
    cx.overview()
        .chats
        .iter()
        .filter(|c| project.map(|p| &c.project == p).unwrap_or(true))
        .collect()
}

pub fn open_last_or_new(cx: &mut Cx) {
    let last = project_chats(cx)
        .into_iter()
        .max_by_key(|c| c.updated)
        .map(|c| c.id.clone());
    match last {
        Some(id) => cx.act(Action::Open {
            spec: ViewSpec::chat(&id),
            place: Place::Current,
        }),
        None => new_chat(cx),
    }
}

pub fn new_chat(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        warn_no_project(cx);
        return;
    };
    cx.act(Action::Request {
        req: ClientRequest::ChatCreate {
            new: NewChat {
                project,
                agent: None,
                profile: None,
                title: None,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    });
}

pub fn new_lead_github(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        warn_no_project(cx);
        return;
    };
    cx.act(Action::Request {
        req: ClientRequest::ChatCreate {
            new: NewChat {
                project,
                agent: Some("lead".into()),
                profile: Some("github".into()),
                title: None,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    });
}

pub fn pick_agent_private(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        warn_no_project(cx);
        return;
    };
    let items = cx
        .catalog()
        .agents
        .iter()
        .filter(|a| a.mode == AgentMode::Primary)
        .map(|a| {
            let project = project.clone();
            let agent = a.name.clone();
            PickItem {
                label: a.name.clone(),
                detail: a.description.clone(),
                actions: vec![Action::Request {
                    req: ClientRequest::ChatCreate {
                        new: NewChat {
                            project,
                            agent: Some(agent),
                            profile: Some("private".into()),
                            title: None,
                        },
                    },
                    then: Then::Open {
                        place: Place::Current,
                    },
                }],
            }
        })
        .collect();
    cx.act(Action::Pick {
        title: "Agent (private)".into(),
        items,
    });
}

pub fn find_chat(cx: &mut Cx) {
    let items = cx
        .overview()
        .chats
        .iter()
        .map(|c| PickItem {
            label: c.title.clone(),
            detail: format!("{} / {}", c.agent, c.profile),
            actions: vec![Action::Open {
                spec: ViewSpec::chat(&c.id),
                place: Place::Current,
            }],
        })
        .collect();
    cx.act(Action::Pick {
        title: "Find chat".into(),
        items,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_tui::Harness;

    const NO_PROJECT_NOTICE: &str = "No project selected: SPC p p to switch, SPC p r to add one";

    fn shows_no_project_notice(f: gakode_tui::CommandFn) -> bool {
        let mut harness = Harness::new(Box::new(ChatView::new(ChatId::default())), 80, 24);
        harness.global(f);
        harness.actions().iter().any(|a| {
            matches!(
                a,
                Action::Notice { level: NoticeLevel::Warn, text } if text.as_str() == NO_PROJECT_NOTICE
            )
        })
    }

    #[test]
    fn new_chat_without_a_project_shows_the_no_project_notice() {
        assert!(shows_no_project_notice(new_chat));
    }

    #[test]
    fn new_lead_github_without_a_project_shows_the_no_project_notice() {
        assert!(shows_no_project_notice(new_lead_github));
    }

    #[test]
    fn pick_agent_private_without_a_project_shows_the_no_project_notice() {
        assert!(shows_no_project_notice(pick_agent_private));
    }

    #[test]
    fn open_last_or_new_without_a_project_shows_the_no_project_notice() {
        assert!(shows_no_project_notice(open_last_or_new));
    }

    #[test]
    fn image_bindings_are_registered_without_colliding_with_existing_keys() {
        let image_commands = ["chat.attach-image", "chat.paste-image", "chat.remove-image"];
        for command in image_commands {
            assert!(
                BINDINGS.iter().any(|(_, _, c)| *c == command),
                "missing binding for {command}"
            );
        }
        let mut keys: Vec<&str> = BINDINGS.iter().map(|(keys, _, _)| *keys).collect();
        let before = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), before, "duplicate key binding in BINDINGS");
    }

    #[test]
    fn every_existing_binding_is_still_present() {
        let expected = [
            "chat.open-last-or-new",
            "chat.new",
            "chat.new-lead-github",
            "chat.pick-agent-private",
            "chat.stop",
            "chat.toggle-window",
            "chat.find",
            "chat.rename",
            "chat.compact",
            "chat.delete",
            "chat.delete-and-new",
            "chat.profile",
            "chat.agent",
            "chat.next-agent",
            "chat.toggle-auto-edit",
            "chat.add-file",
            "chat.approve-all",
            "chat.approve-and-remember",
            "chat.reject-next",
        ];
        for command in expected {
            assert!(
                BINDINGS.iter().any(|(_, _, c)| *c == command),
                "missing pre-existing binding for {command}"
            );
        }
    }
}
