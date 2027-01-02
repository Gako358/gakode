use std::path::PathBuf;
use std::str::FromStr;

use gakode_contracts::{
    ClientRequest, ClientResult, Overview, ProjectState, ProjectSummary, TermKind,
};
use gakode_core::{InputEvent, Key, ProjectId};
use gakode_tui::{App, Capture, Cx, Handled, Registry, RenderCx, View, ViewSpec};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

const LAZYGIT: Option<&str> = option_env!("GAKODE_LAZYGIT");

fn leader() -> Key {
    Key::from_str("C-SPC").unwrap()
}

fn press(app: &mut App, keys: &str) {
    for tok in keys.split_whitespace() {
        let key = Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token: {tok}"));
        app.handle_input(InputEvent::Key { key });
    }
}

fn project() -> ProjectSummary {
    ProjectSummary {
        id: ProjectId::from("p-1"),
        root: PathBuf::from("/tmp/p-1"),
        name: "p-1".into(),
        state: ProjectState::Ready,
        jailed: true,
        profile: "github".into(),
        mcp: vec![],
        warnings: vec![],
        last_used: 0,
    }
}

/// A view that does nothing but carry a `ViewSpec`, so a real `App` can focus a pane and
/// exercise the real `SPC` key dispatch down through `windows::pane_project` into
/// `cx.project()`, instead of calling the registered command function directly.
struct StubView(ViewSpec);

impl View for StubView {
    fn spec(&self) -> ViewSpec {
        self.0.clone()
    }
    fn title(&self) -> String {
        "stub".into()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, _ev: &InputEvent, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        None
    }
}

fn app_on(spec: ViewSpec) -> App {
    let mut registry = Registry::new();
    registry.view("stub-with-project", |arg| {
        Box::new(StubView(ViewSpec {
            kind: "stub-with-project".into(),
            arg: arg.clone(),
        }))
    });
    registry.view("stub-without-project", |_| {
        Box::new(StubView(ViewSpec {
            kind: "stub-without-project".into(),
            arg: Value::Null,
        }))
    });
    gakode_views_git::register(&mut registry);
    App::new(registry, spec, 80, 24, leader()).expect("stub view registered")
}

#[test]
fn register_has_unique_bindings() {
    let mut registry = Registry::new();
    gakode_views_git::register(&mut registry);
}

#[test]
fn git_keys_open_lazygit_at_their_panel() {
    let project = project();
    for (keys, panel) in [
        ("SPC /", "status"),
        ("SPC g g", "status"),
        ("SPC g w", "status"),
        ("SPC g l", "log"),
        ("SPC g b", "branch"),
    ] {
        let mut app = app_on(ViewSpec {
            kind: "stub-with-project".into(),
            arg: serde_json::json!({ "project": project.id.as_str() }),
        });
        app.overview(Overview {
            projects: vec![project.clone()],
            chats: vec![],
            attention: vec![],
            terminals: vec![],
        });
        app.take_outbox();

        press(&mut app, keys);

        let outbox = app.take_outbox();
        let lazygit = LAZYGIT.unwrap_or("lazygit").to_string();
        assert!(
            outbox.iter().any(|(_, req)| matches!(
                req,
                ClientRequest::TermOpen { open }
                    if open.project.as_ref() == Some(&project.id)
                        && open.cwd == project.root
                        && matches!(
                            &open.kind,
                            TermKind::Command { argv } if argv == &vec![lazygit.clone(), panel.to_string()]
                        )
            )),
            "{keys} must open lazygit on the {panel} panel; outbox was {outbox:?}"
        );
    }
}

#[test]
fn git_keys_without_a_project_show_a_notice() {
    for keys in ["SPC /", "SPC g g", "SPC g w", "SPC g l", "SPC g b"] {
        let mut app = app_on(ViewSpec {
            kind: "stub-without-project".into(),
            arg: Value::Null,
        });
        app.take_outbox();

        press(&mut app, keys);

        assert!(
            app.take_outbox().is_empty(),
            "{keys} without a project must not queue a request"
        );
        let screen = app.screen(80, 24).join("\n");
        assert!(
            screen.contains("No project selected"),
            "{keys} without a project must show the no-project notice; screen was:\n{screen}"
        );
    }
}
