use std::path::PathBuf;

use gakode_contracts::{ClientRequest, NoticeLevel, Overview, TermKind, TermOpen};
use gakode_core::ProjectId;
use gakode_tui::{Action, Binding, Cx, Registry, Then};

/// Lazygit loads `<gitdir>/lazygit.yml` on its own (`gui.go`'s
/// `ReloadUserConfigForRepo`), and the jail leaves that path writable by the agent, so the
/// bundled binary built in `nix/rust.nix` is patched to skip it. Only its own default keys
/// apply here.
const LAZYGIT: Option<&str> = option_env!("GAKODE_LAZYGIT");

pub fn register(r: &mut Registry) {
    r.bind(Binding {
        keys: "/",
        label: "lazygit",
        command: "git.status",
    });
    r.bind(Binding {
        keys: "g g",
        label: "lazygit",
        command: "git.status",
    });
    r.bind(Binding {
        keys: "g w",
        label: "lazygit",
        command: "git.worktrees",
    });
    r.bind(Binding {
        keys: "g l",
        label: "lazygit",
        command: "git.log",
    });
    r.bind(Binding {
        keys: "g b",
        label: "lazygit",
        command: "git.branches",
    });

    r.global("git.status", open_status);
    r.global("git.worktrees", open_status);
    r.global("git.log", open_log);
    r.global("git.branches", open_branches);
}

fn open_status(cx: &mut Cx) {
    open_lazygit(cx, "status");
}

fn open_log(cx: &mut Cx) {
    open_lazygit(cx, "log");
}

fn open_branches(cx: &mut Cx) {
    open_lazygit(cx, "branch");
}

fn open_lazygit(cx: &mut Cx, panel: &'static str) {
    let Some(project) = cx.project().cloned() else {
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text: "No project selected".into(),
        });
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
                kind: TermKind::Command {
                    argv: vec![LAZYGIT.unwrap_or("lazygit").into(), panel.into()],
                },
                title: Some("lazygit".into()),
                cols: 80,
                rows: 24,
            },
        },
        then: Then::Popup,
    });
}

fn project_root(overview: &Overview, id: &ProjectId) -> Option<PathBuf> {
    overview
        .projects
        .iter()
        .find(|p| &p.id == id)
        .map(|p| p.root.clone())
}
