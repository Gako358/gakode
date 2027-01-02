use std::str::FromStr;

use gakode_contracts::{
    ClientRequest, ClientResult, Cursor, CursorShape, Push, Row, Run, Style, TermFrame,
};
use gakode_core::{InputEvent, Key, KeyCode, Mods, TermId};
use gakode_tui::{
    Action, Capture, Cx, Handled, Harness, Place, Registry, RenderCx, View, ViewSpec,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

fn row(y: u32, text: &str) -> Row {
    Row {
        y,
        runs: vec![Run {
            text: text.into(),
            cells: text.len() as u16,
            style: Style {
                fg: None,
                bg: None,
                attrs: 0,
            },
        }],
    }
}

#[test]
fn applies_changed_rows_and_keeps_unchanged_ones() {
    let id = TermId::from("m-1");
    let arg = serde_json::json!({ "term": id.as_str() });
    let mut h = Harness::new(gakode_views::term::create(&arg), 20, 3);

    h.push(Push::Term {
        term: id.clone(),
        frame: TermFrame {
            rev: 1,
            full: true,
            cols: 20,
            rows: 3,
            changed: vec![row(0, "first"), row(1, "second")],
            cursor: Some(Cursor {
                row: 0,
                col: 0,
                shape: CursorShape::Block,
            }),
            mouse: false,
            title: "shell".into(),
            scrollback: 0,
        },
    });
    let screen = h.screen();
    assert!(screen.iter().any(|l| l.contains("first")));
    assert!(screen.iter().any(|l| l.contains("second")));

    h.push(Push::Term {
        term: id,
        frame: TermFrame {
            rev: 2,
            full: false,
            cols: 20,
            rows: 3,
            changed: vec![row(1, "edited")],
            cursor: Some(Cursor {
                row: 1,
                col: 0,
                shape: CursorShape::Block,
            }),
            mouse: false,
            title: "shell".into(),
            scrollback: 0,
        },
    });
    let screen = h.screen();
    assert!(
        screen.iter().any(|l| l.contains("first")),
        "unchanged row 0 stays"
    );
    assert!(
        screen.iter().any(|l| l.contains("edited")),
        "changed row 1 updates"
    );
    assert!(
        !screen.iter().any(|l| l.contains("second")),
        "the old text of row 1 is gone"
    );
}

#[test]
fn an_exited_terminal_shows_its_code_and_closes_with_termclose_on_enter() {
    let id = TermId::from("m-1");
    let arg = serde_json::json!({ "term": id.as_str() });
    let mut h = Harness::new(gakode_views::term::create(&arg), 40, 5);

    h.push(Push::TermExited {
        term: id.clone(),
        code: Some(1),
    });
    let screen = h.screen().join("\n");
    assert!(screen.contains("exited"));
    assert!(screen.contains('1'));

    h.key("RET");
    let actions = h.actions();
    assert!(actions.iter().any(|a| matches!(a, Action::CloseWindow)));
    let requests = h.requests();
    assert!(
        requests
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::TermClose { term } if term == &id))
    );
}

#[test]
fn a_frame_wider_than_the_pane_does_not_panic_while_rendering() {
    let id = TermId::from("m-1");
    let arg = serde_json::json!({ "term": id.as_str() });
    let mut h = Harness::new(gakode_views::term::create(&arg), 10, 3);

    let wide_text = "x".repeat(50);
    h.push(Push::Term {
        term: id,
        frame: TermFrame {
            rev: 1,
            full: true,
            cols: 50,
            rows: 3,
            changed: vec![Row {
                y: 0,
                runs: vec![Run {
                    text: wide_text,
                    cells: 50,
                    style: Style {
                        fg: None,
                        bg: None,
                        attrs: 0,
                    },
                }],
            }],
            cursor: None,
            mouse: false,
            title: "shell".into(),
            scrollback: 0,
        },
    });
    let screen = h.screen();
    assert_eq!(screen.len(), 3, "the pane's own area is never exceeded");
    assert_eq!(
        screen[0].chars().count(),
        10,
        "the oversized run is clipped to the pane's width"
    );
}

#[test]
fn opening_watches_with_the_real_pane_size_then_resizes_on_a_later_area_message() {
    let id = TermId::from("m-1");
    let arg = serde_json::json!({ "term": id.as_str() });
    // `Harness::new` now sends one `{"area":{"cols":30,"rows":10}}` message right after
    // `open()`, mirroring the real app (IF-16's new `message` convention).
    let mut h = Harness::new(gakode_views::term::create(&arg), 30, 10);

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    match &requests[0].1 {
        ClientRequest::TermWatch { cols, rows, .. } => {
            assert_eq!(*cols, 30);
            assert_eq!(*rows, 10);
        }
        _ => panic!("expected a TermWatch request sized to the pane, not a stale default"),
    }

    h.message(serde_json::json!({ "area": { "cols": 45, "rows": 12 } }));
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    match &requests[0].1 {
        ClientRequest::TermResize { cols, rows, .. } => {
            assert_eq!(*cols, 45);
            assert_eq!(*rows, 12);
        }
        _ => panic!("expected a TermResize request after the pane grew"),
    }

    // Repeating the same size is a no-op: no third request is sent.
    h.message(serde_json::json!({ "area": { "cols": 45, "rows": 12 } }));
    assert!(h.requests().is_empty());
}

#[test]
fn term_scroll_freezes_the_pane_into_a_readonly_buffer_and_q_returns_to_live() {
    let id = TermId::from("m-1");
    let arg = serde_json::json!({ "term": id.as_str() });
    let mut h = Harness::new(gakode_views::term::create(&arg), 20, 5);
    h.requests();
    h.push(Push::Term {
        term: id,
        frame: TermFrame {
            rev: 1,
            full: true,
            cols: 20,
            rows: 5,
            changed: vec![row(0, "hello")],
            cursor: None,
            mouse: false,
            title: "shell".into(),
            scrollback: 0,
        },
    });

    h.command("term.scroll");
    let requests = h.requests();
    assert!(
        requests
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::TermScrollback { .. })),
        "entering scroll mode pages in scrollback"
    );
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("hello"),
        "the live screen content carries over into scroll mode"
    );
    assert!(screen.contains("SCROLL"), "the pane shows it is frozen");

    h.key("g");
    h.key("g");
    h.key("y");
    h.key("y");
    let actions = h.actions();
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::Clipboard { text } if text.contains("hello"))),
        "yy copies the line to the clipboard"
    );

    h.key("q");
    let screen = h.screen().join("\n");
    assert!(!screen.contains("SCROLL"), "q returns to the live terminal");

    // Live input is forwarded to the terminal again, not swallowed by a stale scroll buffer.
    h.key("x");
    let requests = h.requests();
    assert!(
        requests
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::TermInput { .. }))
    );
}

/// A plain pane that opens `ViewSpec::popup(id)` as a float on `p`, where `id` is the
/// `popup_term` argument given to `spec()` at creation (the registry's factory is a plain
/// `fn`, so it cannot capture the id itself).
struct HostFixture {
    popup: TermId,
}

impl View for HostFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "host".to_string(),
            arg: serde_json::json!({ "popup_term": self.popup.as_str() }),
        }
    }
    fn title(&self) -> String {
        "host".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('p')
        {
            cx.act(Action::Open {
                spec: ViewSpec::popup(&self.popup),
                place: Place::Float,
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

fn host_create(arg: &Value) -> Box<dyn View> {
    let popup = arg
        .get("popup_term")
        .and_then(Value::as_str)
        .map(TermId::from)
        .unwrap_or_default();
    Box::new(HostFixture { popup })
}

fn app_with_an_open_popup(id: &TermId) -> gakode_tui::App {
    let mut r = Registry::new();
    r.view("host", host_create);
    r.view("term", gakode_views::term::create);
    let mut app = gakode_tui::App::new(
        r,
        ViewSpec {
            kind: "host".to_string(),
            arg: serde_json::json!({ "popup_term": id.as_str() }),
        },
        40,
        10,
        Key::from_str("C-SPC").unwrap(),
    )
    .expect("views registered");
    app.handle_input(InputEvent::Key {
        key: Key {
            code: KeyCode::Char('p'),
            mods: Mods::default(),
        },
    });
    assert!(app.has_float(), "the popup opened as a float");
    app
}

#[test]
fn a_popup_closes_itself_on_exit_zero_and_sends_term_close_once() {
    let id = TermId::from("m-1");
    let mut app = app_with_an_open_popup(&id);
    app.take_outbox();

    app.push(Push::TermExited {
        term: id.clone(),
        code: Some(0),
    });

    assert!(!app.has_float(), "a clean exit closes the popup itself");
    let closes = app
        .take_outbox()
        .into_iter()
        .filter(|(_, r)| matches!(r, ClientRequest::TermClose { term } if term == &id))
        .count();
    assert_eq!(closes, 1, "TermClose is sent exactly once, by close()");
}

#[test]
fn a_popup_keeps_the_message_on_a_failed_or_signalled_exit() {
    for code in [Some(1), None] {
        let id = TermId::from("m-1");
        let mut app = app_with_an_open_popup(&id);

        app.push(Push::TermExited {
            term: id.clone(),
            code,
        });
        assert!(
            app.has_float(),
            "a failed or signalled exit ({code:?}) keeps today's message, not auto-close"
        );
        let screen = app.screen(40, 10);
        assert!(
            screen.iter().any(|l| l.contains("exited")),
            "the exit message is shown: {screen:?}"
        );

        app.take_outbox();
        app.handle_input(InputEvent::Key {
            key: Key::from_str("RET").unwrap(),
        });
        assert!(!app.has_float(), "RET closes the popup");
        let closes = app
            .take_outbox()
            .into_iter()
            .filter(|(_, r)| matches!(r, ClientRequest::TermClose { term } if term == &id))
            .count();
        assert_eq!(
            closes, 1,
            "RET must not send TermClose itself as well as close() (code {code:?})"
        );
    }
}
