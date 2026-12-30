use std::str::FromStr;

use gakode_contracts::{ClientResult, NoticeLevel, Push};
use gakode_core::{InputEvent, Key, KeyCode};
use gakode_tui::{Action, App, Binding, Capture, Cx, Handled, Registry, RenderCx, View, ViewSpec};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

struct NormalFixture;

impl View for NormalFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "normal".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "normal".to_string()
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
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        None
    }
}

struct RawFixture;

impl View for RawFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "raw".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "raw".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Raw
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char(' ')
        {
            cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "got-space".to_string(),
            });
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        None
    }
}

#[test]
#[should_panic(expected = "duplicate key binding")]
fn a_duplicate_key_binding_panics() {
    let mut registry = Registry::new();
    // "w m" is already bound by Registry::new() to window.maximize (relative to the
    // leader, reached as "SPC w m" or "C-SPC w m" in a Raw pane).
    registry.bind(Binding {
        keys: "w m",
        label: "duplicate",
        command: "custom.duplicate",
    });
}

#[test]
fn leader_menu_lists_candidates_while_a_sequence_is_pending() {
    let mut registry = Registry::new();
    registry.view("normal", |_| Box::new(NormalFixture));
    let mut app = App::new(
        registry,
        ViewSpec {
            kind: "normal".to_string(),
            arg: Value::Null,
        },
        80,
        6,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("view registered");
    app.handle_input(InputEvent::Key {
        key: Key::from_str("SPC").unwrap(),
    });
    let screen = app.screen(80, 6).join("\n");
    assert!(screen.contains("Maximize window"), "screen was:\n{screen}");
}

#[test]
fn leader_menu_lists_candidates_after_a_two_key_prefix() {
    let mut registry = Registry::new();
    registry.view("normal", |_| Box::new(NormalFixture));
    let mut app = App::new(
        registry,
        ViewSpec {
            kind: "normal".to_string(),
            arg: Value::Null,
        },
        80,
        6,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("view registered");
    app.handle_input(InputEvent::Key {
        key: Key::from_str("SPC").unwrap(),
    });
    app.handle_input(InputEvent::Key {
        key: Key::from_str("w").unwrap(),
    });
    let screen = app.screen(80, 6).join("\n");
    assert!(screen.contains("Rotate windows"), "screen was:\n{screen}");
}

#[test]
fn raw_capture_passes_spc_straight_to_the_view() {
    let mut registry = Registry::new();
    registry.view("raw", |_| Box::new(RawFixture));
    let mut app = App::new(
        registry,
        ViewSpec {
            kind: "raw".to_string(),
            arg: Value::Null,
        },
        40,
        4,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("view registered");
    app.handle_input(InputEvent::Key {
        key: Key::from_str("SPC").unwrap(),
    });
    let screen = app.screen(40, 4).join("\n");
    assert!(
        screen.contains("got-space"),
        "SPC should reach the Raw view's input(), not open a menu"
    );
}
