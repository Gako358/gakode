use serde_json::Value;

use gakode_contracts::{AgentMode, ClientRequest, NewChat};
use gakode_core::ChatId;
use gakode_tui::{Action, Cx, PickItem, Place, Then, View, ViewSpec};

use crate::view::ChatView;

pub const BINDINGS: &[(&str, &str, &str)] = &[
    ("e e", "Open last chat", "chat.open-last-or-new"),
    ("e n", "New chat", "chat.new"),
    ("e g", "New lead chat (github)", "chat.new-lead-github"),
    ("e p", "Pick agent (private)", "chat.pick-agent-private"),
    ("e s", "Stop turn", "chat.stop"),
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
    ("e @", "Add file to prompt", "chat.add-file"),
    ("e y", "Approve all", "chat.approve-all"),
    ("e Y", "Approve and remember", "chat.approve-and-remember"),
    ("e j", "Reject next", "chat.reject-next"),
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
