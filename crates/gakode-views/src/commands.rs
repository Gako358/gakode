use std::path::PathBuf;

use gakode_contracts::{
    ChatState, ClientRequest, NoticeLevel, OpenMode, Overview, TermKind, TermOpen,
};
use gakode_core::{ProjectId, sanitize};
use gakode_tui::{Action, Binding, Cx, PickItem, Place, Registry, Then, ViewSpec};

use crate::actions::confirm_unjailed;
use crate::rows::format_state;

pub fn register(r: &mut Registry) {
    r.bind(Binding {
        keys: "e E",
        label: "open unjailed",
        command: "project.open-unjailed",
    });
    r.bind(Binding {
        keys: "e R",
        label: "restart project worker",
        command: "project.restart",
    });
    r.bind(Binding {
        keys: "e S",
        label: "status",
        command: "project.status",
    });
    r.bind(Binding {
        keys: "e s",
        label: "shut down project",
        command: "project.shutdown",
    });
    r.bind(Binding {
        keys: "o",
        label: "overview",
        command: "overview.open",
    });
    r.bind(Binding {
        keys: "p p",
        label: "switch project",
        command: "project.switch",
    });
    r.bind(Binding {
        keys: "p f",
        label: "find file in neovim",
        command: "project.find-file",
    });
    r.bind(Binding {
        keys: "p w",
        label: "find file in another window",
        command: "project.find-file-other-window",
    });
    r.bind(Binding {
        keys: "p b",
        label: "chats and terminals",
        command: "project.chats-terminals",
    });
    r.bind(Binding {
        keys: "TAB",
        label: "chats and terminals",
        command: "project.chats-terminals",
    });
    r.bind(Binding {
        keys: "p d",
        label: "discover projects",
        command: "project.discover",
    });
    r.bind(Binding {
        keys: "p r",
        label: "add project directory",
        command: "project.add-directory",
    });
    r.bind(Binding {
        keys: "p c",
        label: "clean project list",
        command: "project.clean-list",
    });
    r.bind(Binding {
        keys: "SPC",
        label: "find file",
        command: "project.find-file",
    });
    r.bind(Binding {
        keys: "f g",
        label: "search text",
        command: "project.search-text",
    });
    r.bind(Binding {
        keys: "f f",
        label: "find file",
        command: "project.find-file",
    });
    r.bind(Binding {
        keys: "t t",
        label: "toggle terminal",
        command: "term.toggle",
    });
    r.bind(Binding {
        keys: "t n",
        label: "new terminal",
        command: "term.new",
    });
    r.bind(Binding {
        keys: "t o",
        label: "terminal in another window",
        command: "term.other-window",
    });
    r.bind(Binding {
        keys: "t p",
        label: "floating terminal",
        command: "term.floating",
    });
    r.bind(Binding {
        keys: "t l",
        label: "list terminals",
        command: "term.list",
    });
    r.bind(Binding {
        keys: "t f",
        label: "next terminal",
        command: "term.next",
    });
    r.bind(Binding {
        keys: "t b",
        label: "previous terminal",
        command: "term.prev",
    });
    r.bind(Binding {
        keys: "t r",
        label: "rename terminal",
        command: "term.rename",
    });
    r.bind(Binding {
        keys: "t k",
        label: "send interrupt",
        command: "term.send-interrupt",
    });
    r.bind(Binding {
        keys: "t v",
        label: "neovim in project",
        command: "term.nvim",
    });

    r.global("overview.open", open_overview);
    r.global("project.switch", switch_project);
    r.global("project.find-file", find_file_current);
    r.global("project.find-file-other-window", find_file_split);
    r.global("project.chats-terminals", chats_terminals);
    r.global("project.discover", open_discover);
    r.global("project.add-directory", add_directory);
    r.global("project.clean-list", clean_list);
    r.global("project.search-text", search_text);
    r.global("project.open-unjailed", open_unjailed);
    r.global("project.restart", restart);
    r.global("project.status", open_status);
    r.global("project.shutdown", shutdown_project);
    r.global("term.toggle", term_toggle_fallback);
    r.global("term.new", term_new);
    r.global("term.other-window", term_other_window);
    r.global("term.floating", term_floating);
    r.global("term.list", term_list);
    r.global("term.next", term_sibling_fallback);
    r.global("term.prev", term_sibling_fallback);
    r.global("term.rename", term_rename_fallback);
    r.global("term.send-interrupt", term_interrupt_fallback);
    r.global("term.nvim", term_nvim);
}

pub(crate) fn project_root(overview: &Overview, id: &ProjectId) -> Option<PathBuf> {
    overview
        .projects
        .iter()
        .find(|p| &p.id == id)
        .map(|p| p.root.clone())
}

fn no_project(cx: &mut Cx) {
    cx.act(Action::Notice {
        level: NoticeLevel::Warn,
        text: "No project selected".into(),
    });
}

fn open_overview(cx: &mut Cx) {
    cx.act(Action::Open {
        spec: ViewSpec::overview(),
        place: Place::Current,
    });
}

fn switch_project(cx: &mut Cx) {
    let items = cx
        .overview()
        .projects
        .iter()
        .map(|p| PickItem {
            label: sanitize(&p.name).into_owned(),
            detail: p.root.display().to_string(),
            actions: vec![Action::Request {
                req: ClientRequest::ProjectOpen {
                    root: p.root.clone(),
                    mode: OpenMode::Default,
                },
                then: Then::Open {
                    place: Place::Current,
                },
            }],
        })
        .collect();
    cx.act(Action::Pick {
        title: "Switch project".into(),
        items,
    });
}

fn place_str(place: Place) -> &'static str {
    match place {
        Place::Current => "current",
        Place::Split => "split",
        Place::VSplit => "vsplit",
        Place::Float => "float",
    }
}

fn open_find(cx: &mut Cx, mode: &str, place: Place) {
    let Some(project) = cx.project().cloned() else {
        no_project(cx);
        return;
    };
    let arg =
        serde_json::json!({ "project": project.as_str(), "mode": mode, "place": place_str(place) });
    cx.act(Action::Open {
        spec: ViewSpec {
            kind: "find".to_string(),
            arg,
        },
        place: Place::Float,
    });
}

fn find_file_current(cx: &mut Cx) {
    open_find(cx, "files", Place::Current);
}

fn find_file_split(cx: &mut Cx) {
    open_find(cx, "files", Place::VSplit);
}

fn search_text(cx: &mut Cx) {
    open_find(cx, "text", Place::Current);
}

fn term_nvim(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        no_project(cx);
        return;
    };
    let Some(root) = project_root(cx.overview(), &project) else {
        return;
    };
    cx.act(Action::Request {
        req: ClientRequest::TermOpen {
            open: TermOpen {
                project: Some(project),
                cwd: root,
                kind: TermKind::Editor {
                    path: None,
                    line: None,
                },
                title: Some("nvim".into()),
                cols: 80,
                rows: 24,
            },
        },
        then: Then::Open {
            place: Place::Current,
        },
    });
}

fn chats_terminals(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        no_project(cx);
        return;
    };
    let overview = cx.overview();
    let mut items: Vec<PickItem> = overview
        .chats
        .iter()
        .filter(|c| c.project == project)
        .map(|chat| PickItem {
            label: sanitize(&chat.title).into_owned(),
            detail: format_state(&chat.state),
            actions: vec![Action::Open {
                spec: ViewSpec::chat(&chat.id),
                place: Place::Current,
            }],
        })
        .collect();
    items.extend(
        overview
            .terminals
            .iter()
            .filter(|t| t.project.as_ref() == Some(&project))
            .map(|term| PickItem {
                label: sanitize(&term.title).into_owned(),
                detail: "terminal".into(),
                actions: vec![Action::Open {
                    spec: ViewSpec::term(&term.id),
                    place: Place::Current,
                }],
            }),
    );
    cx.act(Action::Pick {
        title: "Chats and terminals".into(),
        items,
    });
}

fn open_discover(cx: &mut Cx) {
    cx.act(Action::Open {
        spec: ViewSpec {
            kind: "discover".to_string(),
            arg: serde_json::Value::Null,
        },
        place: Place::Float,
    });
}

fn add_directory(cx: &mut Cx) {
    cx.act(Action::Prompt {
        label: "Add project directory (absolute path)".into(),
        initial: String::new(),
        run: Box::new(|text| {
            vec![Action::Request {
                req: ClientRequest::ProjectOpen {
                    root: PathBuf::from(text),
                    mode: OpenMode::Default,
                },
                then: Then::Open {
                    place: Place::Current,
                },
            }]
        }),
    });
}

fn clean_list(cx: &mut Cx) {
    let stale: Vec<ProjectId> = cx
        .overview()
        .projects
        .iter()
        .filter(|p| !p.root.exists())
        .map(|p| p.id.clone())
        .collect();
    for id in stale {
        cx.request(ClientRequest::ProjectForget { project: id });
    }
}

fn open_unjailed(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        no_project(cx);
        return;
    };
    let Some(p) = cx.overview().projects.iter().find(|p| p.id == project) else {
        return;
    };
    let action = confirm_unjailed(&p.name, p.root.clone());
    cx.act(action);
}

fn restart(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        no_project(cx);
        return;
    };
    cx.request(ClientRequest::ProjectRestart { project });
}

fn open_status(cx: &mut Cx) {
    let origin = cx.project().cloned();
    let arg = serde_json::json!({
        "scope": "all",
        "origin": origin.as_ref().map(ProjectId::as_str),
    });
    cx.act(Action::Open {
        spec: ViewSpec {
            kind: "status".to_string(),
            arg,
        },
        place: Place::Float,
    });
}

pub(crate) fn running_chats(overview: &Overview, project: &ProjectId) -> usize {
    overview
        .chats
        .iter()
        .filter(|c| {
            &c.project == project
                && (!matches!(
                    c.state,
                    ChatState::Idle | ChatState::Failed { .. } | ChatState::Interrupted
                ) || c.queued > 0)
        })
        .count()
}

pub(crate) fn live_terminals(overview: &Overview, project: &ProjectId) -> usize {
    overview
        .terminals
        .iter()
        .filter(|t| t.project.as_ref() == Some(project) && t.exited.is_none())
        .count()
}

fn shutdown_project(cx: &mut Cx) {
    let Some(project) = cx.project().cloned() else {
        no_project(cx);
        return;
    };
    let overview = cx.overview();
    let Some(p) = overview.projects.iter().find(|p| p.id == project) else {
        return;
    };
    let name = sanitize(&p.name).into_owned().replace(['\n', '\t'], " ");
    let chats = running_chats(overview, &project);
    let terminals = live_terminals(overview, &project);

    let actions = vec![
        Action::Command {
            id: "window.close-others-in-project".to_string(),
        },
        Action::Open {
            spec: ViewSpec::overview(),
            place: Place::Current,
        },
        Action::Request {
            req: ClientRequest::ProjectClose {
                project: project.clone(),
            },
            then: Then::Nothing,
        },
        Action::Notice {
            level: NoticeLevel::Info,
            text: format!("Shutting down {name}"),
        },
    ];

    if chats == 0 && terminals == 0 {
        for action in actions {
            cx.act(action);
        }
        return;
    }

    let mut lines = vec![
        format!("Shut down {name}?"),
        format!(
            "Stops {chats} running {} and {terminals} {}.",
            if chats == 1 { "chat" } else { "chats" },
            if terminals == 1 {
                "terminal"
            } else {
                "terminals"
            }
        ),
    ];
    if terminals > 0 {
        lines.push("Unsaved Neovim edits are lost.".to_string());
    }
    lines.push("y: shut down  n: cancel".to_string());

    cx.act(Action::Confirm {
        text: lines.join("\n"),
        yes: actions,
    });
}

fn open_shell(cx: &mut Cx, place: Place) {
    let project = cx.project().cloned();
    let cwd = project
        .as_ref()
        .and_then(|id| project_root(cx.overview(), id))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    cx.act(Action::Request {
        req: ClientRequest::TermOpen {
            open: TermOpen {
                project,
                cwd,
                kind: TermKind::Shell,
                title: None,
                cols: 80,
                rows: 24,
            },
        },
        then: Then::Open { place },
    });
}

fn term_new(cx: &mut Cx) {
    open_shell(cx, Place::Current);
}

fn term_other_window(cx: &mut Cx) {
    open_shell(cx, Place::VSplit);
}

fn term_floating(cx: &mut Cx) {
    open_shell(cx, Place::Float);
}

/// Reached only when the focused pane is not itself a terminal (see `TermView::command`,
/// which hides its own pane on `term.toggle`): shows the project's last terminal again, or
/// starts a new shell if it has none.
fn term_toggle_fallback(cx: &mut Cx) {
    let project = cx.project().cloned();
    let last = cx
        .overview()
        .terminals
        .iter()
        .rfind(|t| t.exited.is_none() && (project.is_none() || t.project == project))
        .cloned();
    match last {
        Some(t) => cx.act(Action::Open {
            spec: ViewSpec::term(&t.id),
            place: Place::Current,
        }),
        None => open_shell(cx, Place::Current),
    }
}

fn term_list(cx: &mut Cx) {
    let project = cx.project().cloned();
    let overview = cx.overview();
    let items = overview
        .terminals
        .iter()
        .filter(|t| project.is_none() || t.project == project)
        .map(|t| PickItem {
            label: sanitize(&t.title).into_owned(),
            detail: match t.exited {
                Some(code) => format!("exited {code}"),
                None => String::new(),
            },
            actions: vec![Action::Open {
                spec: ViewSpec::term(&t.id),
                place: Place::Current,
            }],
        })
        .collect();
    cx.act(Action::Pick {
        title: "Terminals".into(),
        items,
    });
}

fn term_sibling_fallback(cx: &mut Cx) {
    notice_no_terminal(cx);
}

fn term_rename_fallback(cx: &mut Cx) {
    notice_no_terminal(cx);
}

fn term_interrupt_fallback(cx: &mut Cx) {
    notice_no_terminal(cx);
}

fn notice_no_terminal(cx: &mut Cx) {
    cx.act(Action::Notice {
        level: NoticeLevel::Info,
        text: "No terminal focused".into(),
    });
}
