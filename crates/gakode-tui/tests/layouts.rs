use std::str::FromStr;

use gakode_contracts::{ClientResult, Push};
use gakode_core::{InputEvent, Key};
use gakode_tui::{Action, App, Capture, Cx, Handled, Place, Registry, RenderCx, View, ViewSpec};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

struct Fixture {
    name: &'static str,
    open_other: Option<(char, &'static str, Place)>,
}

impl View for Fixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: self.name.to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        self.name.to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        let gakode_core::KeyCode::Char(c) = key.code else {
            return Handled::No;
        };
        if let Some((trigger, kind, place)) = self.open_other
            && c == trigger
        {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: kind.to_string(),
                    arg: Value::Null,
                },
                place,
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
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        buf.set_string(area.x, area.y, self.name, ratatui::style::Style::default());
        None
    }
}

fn registry() -> Registry {
    let mut r = Registry::new();
    r.view("AAA", |_| {
        Box::new(Fixture {
            name: "AAA",
            open_other: Some(('o', "BBB", Place::VSplit)),
        })
    });
    r.view("BBB", |_| {
        Box::new(Fixture {
            name: "BBB",
            open_other: None,
        })
    });
    r
}

fn start_app() -> App {
    App::new(
        registry(),
        ViewSpec {
            kind: "AAA".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("start view registered")
}

fn press(app: &mut App, keys: &str) {
    for tok in keys.split_whitespace() {
        let key = Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token in test: {tok}"));
        app.handle_input(InputEvent::Key { key });
    }
}

#[test]
fn vim_window_split_opens_a_second_pane_with_the_same_view() {
    let mut app = start_app();
    assert_eq!(app.pane_count(), 1);
    press(&mut app, "C-w s");
    assert_eq!(app.pane_count(), 2);
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.matches("AAA").count() >= 2,
        "both panes should show the same view's content, screen was:\n{screen}"
    );
}

#[test]
fn closing_a_window_returns_to_a_single_pane() {
    let mut app = start_app();
    press(&mut app, "C-w v");
    assert_eq!(app.pane_count(), 2);
    press(&mut app, "SPC Backspace");
    assert_eq!(app.pane_count(), 1);
}

#[test]
fn vsplit_action_opens_a_different_view_beside_the_current_one() {
    let mut app = start_app();
    press(&mut app, "o");
    assert_eq!(app.pane_count(), 2);
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("AAA"));
    assert!(screen.contains("BBB"));
}

#[test]
fn rotate_changes_the_rendered_pane_order() {
    let mut app = start_app();
    press(&mut app, "o");
    let before = app.screen(40, 10);
    press(&mut app, "SPC w r");
    let after = app.screen(40, 10);
    assert_ne!(
        before, after,
        "rotating the split should change which side each pane is drawn on"
    );
}

#[test]
fn maximize_shows_only_the_focused_pane() {
    let mut app = start_app();
    press(&mut app, "o");
    assert!(!app.is_maximized());
    press(&mut app, "SPC w m");
    assert!(app.is_maximized());
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("BBB"),
        "the split opened BBB and gave it focus"
    );
    assert!(
        !screen.contains("AAA"),
        "maximized means the other pane is not drawn"
    );
    press(&mut app, "C-w m");
    assert!(!app.is_maximized());
}
