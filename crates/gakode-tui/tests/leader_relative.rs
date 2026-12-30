use std::str::FromStr;

use gakode_contracts::{ClientResult, Push};
use gakode_core::{InputEvent, Key};
use gakode_tui::{App, Binding, Capture, Cx, Handled, Registry, RenderCx, View, ViewSpec};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

/// Records every key and every command it receives; `capture` comes from `arg` so one
/// factory fn can stand in for a Normal, Text or Raw pane.
struct RecordingFixture {
    capture: Capture,
    received_keys: Vec<Key>,
    received_commands: Vec<String>,
}

fn make_recording(arg: &Value) -> Box<dyn View> {
    let capture = match arg.get("capture").and_then(|v| v.as_str()) {
        Some("raw") => Capture::Raw,
        Some("text") => Capture::Text,
        _ => Capture::Normal,
    };
    Box::new(RecordingFixture {
        capture,
        received_keys: Vec::new(),
        received_commands: Vec::new(),
    })
}

impl View for RecordingFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "rec".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "rec".to_string()
    }
    fn capture(&self) -> Capture {
        self.capture
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, _cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev {
            self.received_keys.push(*key);
        }
        Handled::No
    }
    fn command(&mut self, id: &str, _cx: &mut Cx) -> Handled {
        self.received_commands.push(id.to_string());
        // Only claim the test's own commands; real window.* commands (e.g. "SPC q") must
        // still fall through to App's own handling.
        if id.starts_with("test.") {
            Handled::Yes
        } else {
            Handled::No
        }
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!(
            "keys={} cmds={}",
            self.received_keys.len(),
            self.received_commands.join(",")
        );
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn leader() -> Key {
    Key::from_str("C-SPC").unwrap()
}

fn start(capture: &str, registry: Registry) -> App {
    App::new(
        registry,
        ViewSpec {
            kind: "rec".to_string(),
            arg: json!({ "capture": capture }),
        },
        40,
        10,
        leader(),
    )
    .expect("rec view registered")
}

fn press(app: &mut App, keys: &str) {
    for tok in keys.split_whitespace() {
        let key = Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token in test: {tok}"));
        app.handle_input(InputEvent::Key { key });
    }
}

#[test]
fn spc_e_n_runs_its_leader_relative_binding() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    r.bind(Binding {
        keys: "e n",
        label: "New chat",
        command: "test.e-n",
    });
    let mut app = start("normal", r);
    press(&mut app, "SPC e n");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("cmds=test.e-n"), "screen was:\n{screen}");
}

#[test]
fn spc_spc_runs_the_spc_relative_binding() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    r.bind(Binding {
        keys: "SPC",
        label: "Search text",
        command: "test.search",
    });
    let mut app = start("normal", r);
    press(&mut app, "SPC SPC");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("cmds=test.search"), "screen was:\n{screen}");
}

#[test]
fn spc_tab_runs_its_leader_relative_binding() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    r.bind(Binding {
        keys: "TAB",
        label: "Project chats and terminals",
        command: "test.tab",
    });
    let mut app = start("normal", r);
    press(&mut app, "SPC TAB");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("cmds=test.tab"), "screen was:\n{screen}");
}

#[test]
fn spc_q_detaches() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    let mut app = start("normal", r);
    press(&mut app, "SPC q");
    assert_eq!(app.exit(), Some(&gakode_tui::Exit::Detached));
}

#[test]
fn a_raw_pane_runs_the_same_leader_relative_bindings_via_the_terminal_leader() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    r.bind(Binding {
        keys: "e n",
        label: "New chat",
        command: "test.e-n",
    });
    let mut app = start("raw", r);
    press(&mut app, "C-SPC e n");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("cmds=test.e-n"), "screen was:\n{screen}");
}

#[test]
fn text_capture_types_spc_as_a_space_instead_of_opening_the_leader() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    let mut app = start("text", r);
    press(&mut app, "SPC");
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("keys=1"),
        "SPC must reach the Text view as a literal key:\n{screen}"
    );
    assert!(
        screen.contains("cmds="),
        "no command should have run:\n{screen}"
    );
}

#[test]
fn c_w_works_in_a_normal_pane_and_never_reaches_the_view() {
    let mut r = Registry::new();
    r.view("rec", make_recording);
    let mut app = start("normal", r);
    press(&mut app, "C-w");
    press(&mut app, "z"); // not one of the known C-w continuations
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("keys=0"),
        "C-w and its continuation must never reach the view:\n{screen}"
    );
}

#[test]
fn c_w_is_forwarded_as_an_ordinary_key_outside_a_normal_pane() {
    for capture in ["raw", "text"] {
        let mut r = Registry::new();
        r.view("rec", make_recording);
        let mut app = start(capture, r);
        press(&mut app, "C-w");
        let screen = app.screen(40, 10).join("\n");
        assert!(
            screen.contains("keys=1"),
            "capture {capture}: C-w must reach the view, screen was:\n{screen}"
        );
    }
}
