use std::str::FromStr;

use gakode_contracts::testing::project_summary;
use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, Overview, ProjectState, Push,
};
use gakode_core::{ChatId, InputEvent, Key, KeyCode, Mods, MouseButton, MouseKind};
use gakode_tui::{
    Action, App, Binding, Capture, Cx, Handled, PickItem, Place, Registry, RenderCx, Then, View,
    ViewSpec,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

fn leader() -> Key {
    Key::from_str("C-SPC").unwrap()
}

fn press(app: &mut App, keys: &str) {
    for tok in keys.split_whitespace() {
        let key = Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token in test: {tok}"));
        app.handle_input(InputEvent::Key { key });
    }
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_input(InputEvent::Key {
            key: Key {
                code: KeyCode::Char(c),
                mods: Mods::default(),
            },
        });
    }
}

fn key_event(code: KeyCode) -> InputEvent {
    InputEvent::Key {
        key: Key {
            code,
            mods: Mods::default(),
        },
    }
}

// -- a view that records the last {"area": {"cols","rows"}} message and renders it --

struct SizeFixture {
    name: &'static str,
    open_other: Option<Place>,
    last_area: Option<(u64, u64)>,
}

impl View for SizeFixture {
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
        if let (KeyCode::Char('o'), Some(place)) = (key.code, self.open_other) {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: "size-b".to_string(),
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
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        if let Some(area) = value.get("area") {
            let cols = area.get("cols").and_then(|v| v.as_u64()).unwrap_or(0);
            let rows = area.get("rows").and_then(|v| v.as_u64()).unwrap_or(0);
            self.last_area = Some((cols, rows));
        }
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = match self.last_area {
            Some((c, r)) => format!("{}:{c}x{r}", self.name),
            None => format!("{}:none", self.name),
        };
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn gaps_registry() -> Registry {
    let mut r = Registry::new();
    r.view("size-a", |_| {
        Box::new(SizeFixture {
            name: "size-a",
            open_other: Some(Place::VSplit),
            last_area: None,
        })
    });
    r.view("size-b", |_| {
        Box::new(SizeFixture {
            name: "size-b",
            open_other: None,
            last_area: None,
        })
    });
    r
}

fn start(kind: &str, cols: u16, rows: u16) -> App {
    App::new(
        gaps_registry(),
        ViewSpec {
            kind: kind.to_string(),
            arg: Value::Null,
        },
        cols,
        rows,
        leader(),
    )
    .expect("view registered")
}

#[test]
fn a_pane_is_told_its_inner_size_once_after_open() {
    let mut app = start("size-a", 40, 10);
    let screen = app.screen(40, 10).join("\n");
    // The status bars take rows 0 and 9; Block::inner() of the remaining 40x8 rect
    // with Borders::ALL is 38x6.
    assert!(screen.contains("size-a:38x6"), "screen was:\n{screen}");
}

#[test]
fn panes_are_told_their_new_size_after_a_split() {
    let mut app = start("size-a", 40, 10);
    press(&mut app, "o");
    let screen = app.screen(40, 10).join("\n");
    assert!(
        !screen.contains("size-a:38x6"),
        "the left pane should have shrunk:\n{screen}"
    );
    assert!(
        !screen.contains("size-a:none"),
        "the left pane must have been re-told its size:\n{screen}"
    );
    assert!(
        !screen.contains("size-b:none"),
        "the new right pane must have been told its size:\n{screen}"
    );
}

#[test]
fn panes_are_told_their_new_size_after_the_outer_terminal_resizes() {
    let mut app = start("size-a", 40, 10);
    assert!(app.screen(40, 10).join("\n").contains("size-a:38x6"));
    app.resize(20, 6);
    let screen = app.screen(20, 6).join("\n");
    assert!(screen.contains("size-a:18x2"), "screen was:\n{screen}");
}

// -- a Raw-capture view that records the last command id it received --

struct RawCommandFixture {
    last_command: Option<String>,
}

impl View for RawCommandFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "raw-cmd".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "raw-cmd".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Raw
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, _cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char(' ')
            && key.mods.ctrl
        {
            self.last_command = Some("literal-c-spc".to_string());
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, id: &str, _cx: &mut Cx) -> Handled {
        self.last_command = Some(id.to_string());
        Handled::Yes
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = self
            .last_command
            .clone()
            .unwrap_or_else(|| "none".to_string());
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn start_raw(cols: u16, rows: u16) -> App {
    let mut r = Registry::new();
    r.view("raw-cmd", |_| {
        Box::new(RawCommandFixture { last_command: None })
    });
    App::new(
        r,
        ViewSpec {
            kind: "raw-cmd".to_string(),
            arg: Value::Null,
        },
        cols,
        rows,
        leader(),
    )
    .expect("view registered")
}

#[test]
fn c_spc_esc_sends_term_scroll_to_the_focused_view() {
    let mut app = start_raw(40, 10);
    press(&mut app, "C-SPC ESC");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("term.scroll"), "screen was:\n{screen}");
}

#[test]
fn c_spc_c_spc_sends_the_leader_literally() {
    let mut app = start_raw(40, 10);
    press(&mut app, "C-SPC C-SPC");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("literal-c-spc"), "screen was:\n{screen}");
}

// -- item 5a/5b: pushes reach every pane, responses reach the pane that asked --

struct RequestingFixture {
    name: &'static str,
    requested_tag: Option<u64>,
    responded: bool,
    pushes_seen: u32,
    open_other: bool,
}

impl View for RequestingFixture {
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
        match key.code {
            KeyCode::Char('r') => {
                self.requested_tag = Some(cx.request(ClientRequest::Status));
                Handled::Yes
            }
            KeyCode::Char('o') if self.open_other => {
                cx.act(Action::Open {
                    spec: ViewSpec {
                        kind: "req-b".to_string(),
                        arg: Value::Null,
                    },
                    place: Place::VSplit,
                });
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {
        self.pushes_seen += 1;
    }
    fn response(&mut self, tag: u64, _result: &ClientResult, _cx: &mut Cx) {
        if Some(tag) == self.requested_tag {
            self.responded = true;
        }
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!("{}:p={} r={}", self.name, self.pushes_seen, self.responded);
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn start_requesting(cols: u16, rows: u16) -> App {
    let mut r = Registry::new();
    r.view("req-a", |_| {
        Box::new(RequestingFixture {
            name: "req-a",
            requested_tag: None,
            responded: false,
            pushes_seen: 0,
            open_other: true,
        })
    });
    r.view("req-b", |_| {
        Box::new(RequestingFixture {
            name: "req-b",
            requested_tag: None,
            responded: false,
            pushes_seen: 0,
            open_other: false,
        })
    });
    App::new(
        r,
        ViewSpec {
            kind: "req-a".to_string(),
            arg: Value::Null,
        },
        cols,
        rows,
        leader(),
    )
    .expect("view registered")
}

#[test]
fn a_push_reaches_a_pane_that_is_not_focused() {
    let mut app = start_requesting(60, 10);
    press(&mut app, "o"); // req-b opens and takes focus
    app.push(Push::Bell {
        term: gakode_core::TermId::from("m-x"),
    });
    let screen = app.screen(60, 10).join("\n");
    assert!(
        screen.contains("req-a:p=1"),
        "the unfocused pane should also see the push:\n{screen}"
    );
    assert!(screen.contains("req-b:p=1"), "screen was:\n{screen}");
}

#[test]
fn a_response_reaches_the_pane_that_asked_even_after_focus_moves() {
    let mut app = start_requesting(60, 10);
    press(&mut app, "r"); // req-a (focused) requests
    let outbox = app.take_outbox();
    let tag = outbox
        .iter()
        .find_map(|(tag, req)| {
            if matches!(req, ClientRequest::Status) {
                Some(*tag)
            } else {
                None
            }
        })
        .expect("the status request should be queued");
    press(&mut app, "o"); // focus moves to req-b
    app.complete(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );
    let screen = app.screen(60, 10).join("\n");
    assert!(
        screen.contains("req-a:p=0 r=true"),
        "req-a asked and must see its own response:\n{screen}"
    );
    assert!(
        screen.contains("req-b:p=0 r=false"),
        "req-b never asked anything:\n{screen}"
    );
}

struct FloatRequestOpenerFixture;

impl View for FloatRequestOpenerFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "float-request-opener".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "float-request-opener".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('f')
        {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: "request-float".to_string(),
                    arg: Value::Null,
                },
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

struct RequestFloatFixture {
    pending_tag: Option<u64>,
    responses: u32,
}

impl View for RequestFloatFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "request-float".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "request-float".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev {
            match key.code {
                KeyCode::Char('r') => {
                    self.pending_tag = Some(cx.request(ClientRequest::Status));
                    return Handled::Yes;
                }
                KeyCode::Char('p') => {
                    cx.act(Action::Prompt {
                        label: "Overlay".to_string(),
                        initial: String::new(),
                        run: Box::new(|_| vec![]),
                    });
                    return Handled::Yes;
                }
                KeyCode::Char('x') => {
                    cx.act(Action::Open {
                        spec: ViewSpec {
                            kind: "replacement-float".to_string(),
                            arg: Value::Null,
                        },
                        place: Place::Current,
                    });
                    return Handled::Yes;
                }
                _ => {}
            }
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, tag: u64, _result: &ClientResult, _cx: &mut Cx) {
        if Some(tag) == self.pending_tag {
            self.responses += 1;
        }
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!("request-float:responses={}", self.responses);
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

struct ReplacementFloatFixture {
    responses: u32,
}

impl View for ReplacementFloatFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "replacement-float".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "replacement-float".to_string()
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
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {
        self.responses += 1;
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!("replacement-float:responses={}", self.responses);
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn start_float_requester(cols: u16, rows: u16) -> App {
    let mut r = Registry::new();
    r.view("float-request-opener", |_| {
        Box::new(FloatRequestOpenerFixture)
    });
    r.view("request-float", |_| {
        Box::new(RequestFloatFixture {
            pending_tag: None,
            responses: 0,
        })
    });
    r.view("replacement-float", |_| {
        Box::new(ReplacementFloatFixture { responses: 0 })
    });
    App::new(
        r,
        ViewSpec {
            kind: "float-request-opener".to_string(),
            arg: Value::Null,
        },
        cols,
        rows,
        leader(),
    )
    .expect("view registered")
}

#[test]
fn a_response_reaches_the_float_that_asked_even_with_a_prompt_overlay() {
    let mut app = start_float_requester(60, 12);
    press(&mut app, "f");
    press(&mut app, "r");
    let outbox = app.take_outbox();
    let tag = outbox
        .iter()
        .find_map(|(tag, req)| {
            if matches!(req, ClientRequest::Status) {
                Some(*tag)
            } else {
                None
            }
        })
        .expect("the status request should be queued");

    press(&mut app, "p");
    app.complete(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );
    app.handle_input(key_event(KeyCode::Esc));

    let screen = app.screen(60, 12).join("\n");
    assert!(
        screen.contains("request-float:responses=1"),
        "the requesting float should receive its delayed response under overlay:\n{screen}"
    );
}

#[test]
fn a_response_does_not_reach_a_new_float_after_the_requesting_float_is_closed() {
    let mut app = start_float_requester(60, 12);
    press(&mut app, "f");
    press(&mut app, "r");
    let outbox = app.take_outbox();
    let tag = outbox
        .iter()
        .find_map(|(tag, req)| {
            if matches!(req, ClientRequest::Status) {
                Some(*tag)
            } else {
                None
            }
        })
        .expect("the status request should be queued");

    app.handle_input(key_event(KeyCode::Esc));
    press(&mut app, "f");
    app.complete(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );

    let screen = app.screen(60, 12).join("\n");
    assert!(
        screen.contains("request-float:responses=0"),
        "closed float responses must not be rerouted to a replacement at the same depth:\n{screen}"
    );
}

#[test]
fn a_response_does_not_reach_a_replacement_float_after_place_current_replaces_it() {
    let mut app = start_float_requester(60, 12);
    press(&mut app, "f");
    press(&mut app, "r");
    let outbox = app.take_outbox();
    let tag = outbox
        .iter()
        .find_map(|(tag, req)| {
            if matches!(req, ClientRequest::Status) {
                Some(*tag)
            } else {
                None
            }
        })
        .expect("the status request should be queued");

    press(&mut app, "x");
    app.complete(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );

    let screen = app.screen(60, 12).join("\n");
    assert!(
        screen.contains("replacement-float:responses=0"),
        "replaced float responses must not be rerouted to the new float in the same slot:\n{screen}"
    );
}

// -- item 5c: a closed view gets close() --

struct ClosableFixture {
    close_notice: &'static str,
}

impl View for ClosableFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "closable".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "closable".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, cx: &mut Cx) {
        cx.act(Action::Notice {
            level: NoticeLevel::Info,
            text: self.close_notice.to_string(),
        });
    }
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

#[test]
fn closing_a_window_calls_close_on_its_view() {
    let mut r = Registry::new();
    r.view("closable", |_| {
        Box::new(ClosableFixture {
            close_notice: "closable-closed",
        })
    });
    r.view("other", |_| {
        Box::new(ClosableFixture {
            close_notice: "other-closed",
        })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "closable".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");
    press(&mut app, "C-w v");
    press(&mut app, "SPC Backspace");
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains("closable-closed"), "screen was:\n{screen}");
}

// -- item 5d: Then::Open for chat, project and terminal responses --

struct OpenerFixture {
    then_spec_kind: &'static str,
}

impl View for OpenerFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "opener".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "opener".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('o')
        {
            cx.act(Action::Request {
                req: ClientRequest::Status,
                then: Then::Open {
                    place: Place::Current,
                },
            });
            return Handled::Yes;
        }
        let _ = self.then_spec_kind;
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

struct OpenedFixture {
    marker: &'static str,
    last_area: Option<(u64, u64)>,
}

impl View for OpenedFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: self.marker.to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        self.marker.to_string()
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
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        if let Some(area) = value.get("area") {
            let cols = area.get("cols").and_then(|v| v.as_u64()).unwrap_or(0);
            let rows = area.get("rows").and_then(|v| v.as_u64()).unwrap_or(0);
            self.last_area = Some((cols, rows));
        }
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = match self.last_area {
            Some((c, r)) => format!("{}:{c}x{r}", self.marker),
            None => format!("{}:none", self.marker),
        };
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn then_open_test(response: ClientResponse, expected_marker: &'static str) {
    let mut r = Registry::new();
    r.view("opener", |_| Box::new(OpenerFixture { then_spec_kind: "" }));
    r.view("chat", |_| {
        Box::new(OpenedFixture {
            marker: "OPENED-CHAT",
            last_area: None,
        })
    });
    r.view("project", |_| {
        Box::new(OpenedFixture {
            marker: "OPENED-PROJECT",
            last_area: None,
        })
    });
    r.view("term", |_| {
        Box::new(OpenedFixture {
            marker: "OPENED-TERM",
            last_area: None,
        })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "opener".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");
    // The initial "opener" view was already opened and sized by `App::new` at the
    // same rect the replacement view below will occupy, reproducing the case where
    // `Place::Current` replaces a view without the pane's rect changing size.
    press(&mut app, "o");
    let outbox = app.take_outbox();
    let tag = outbox
        .iter()
        .find_map(|(tag, req)| {
            if matches!(req, ClientRequest::Status) {
                Some(*tag)
            } else {
                None
            }
        })
        .expect("the status request should be queued");
    app.complete(tag, ClientResult::Ok { value: response });
    let screen = app.screen(40, 10).join("\n");
    assert!(screen.contains(expected_marker), "screen was:\n{screen}");
    assert!(
        screen.contains(&format!("{expected_marker}:38x6")),
        "replaced view never received the area message: {screen}"
    );
}

#[test]
fn then_open_opens_a_chat_view_for_a_chat_response() {
    then_open_test(
        ClientResponse::Chat {
            id: ChatId::from("c-test"),
        },
        "OPENED-CHAT",
    );
}

#[test]
fn then_open_opens_a_project_view_for_a_project_response() {
    then_open_test(
        ClientResponse::Project {
            id: gakode_core::ProjectId::from("p-test"),
        },
        "OPENED-PROJECT",
    );
}

#[test]
fn then_open_opens_a_term_view_for_a_term_response() {
    then_open_test(
        ClientResponse::Term {
            id: gakode_core::TermId::from("m-test"),
        },
        "OPENED-TERM",
    );
}

// -- item 5e: a Pick float filters its items while the user types --

struct PickOpenerFixture;

impl View for PickOpenerFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "pick-opener".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "pick-opener".to_string()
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
            cx.act(Action::Pick {
                title: "Pick one".to_string(),
                items: vec![
                    PickItem {
                        label: "alpha".to_string(),
                        detail: String::new(),
                        actions: vec![Action::Notice {
                            level: NoticeLevel::Info,
                            text: "picked-alpha".to_string(),
                        }],
                    },
                    PickItem {
                        label: "beta".to_string(),
                        detail: String::new(),
                        actions: vec![Action::Notice {
                            level: NoticeLevel::Info,
                            text: "picked-beta".to_string(),
                        }],
                    },
                ],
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
fn a_pick_float_filters_while_typing() {
    let mut r = Registry::new();
    r.view("pick-opener", |_| Box::new(PickOpenerFixture));
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "pick-opener".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");
    press(&mut app, "p");
    assert!(app.has_float());
    type_text(&mut app, "bet");
    app.handle_input(key_event(KeyCode::Enter));
    assert!(!app.has_float());
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("picked-beta"),
        "typing \"bet\" should filter down to beta:\n{screen}"
    );
    assert!(
        !screen.contains("picked-alpha"),
        "alpha should have been filtered out:\n{screen}"
    );
}

struct PickMessageFixture {
    picked_messages: u32,
}

impl View for PickMessageFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "pick-message".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "pick-message".to_string()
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
            cx.act(Action::Pick {
                title: "Pick message".to_string(),
                items: vec![PickItem {
                    label: "send".to_string(),
                    detail: String::new(),
                    actions: vec![Action::Message {
                        value: json!({"kind": "picked"}),
                    }],
                }],
            });
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        if value.get("kind").and_then(Value::as_str) == Some("picked") {
            self.picked_messages += 1;
        }
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!("picked={}", self.picked_messages);
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

#[test]
fn picker_enter_closes_before_delivering_item_messages_to_the_pane() {
    let mut r = Registry::new();
    r.view("pick-message", |_| {
        Box::new(PickMessageFixture { picked_messages: 0 })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "pick-message".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "p");
    assert!(app.has_float());
    app.handle_input(key_event(KeyCode::Enter));

    assert!(!app.has_float(), "picker should close on Enter");
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("picked=1"),
        "the picker callback message should reach the pane after close:\n{screen}"
    );
}

struct ConfirmPaneFixture {
    pane_messages: u32,
}

impl View for ConfirmPaneFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "confirm-pane".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "confirm-pane".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('c')
        {
            cx.act(Action::Confirm {
                text: "confirm pane message".to_string(),
                yes: vec![Action::Message {
                    value: json!({"kind": "pane-confirmed"}),
                }],
            });
            return Handled::Yes;
        }
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('f')
        {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: "confirm-float".to_string(),
                    arg: Value::Null,
                },
                place: Place::Float,
            });
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        if value.get("kind").and_then(Value::as_str) == Some("pane-confirmed") {
            self.pane_messages += 1;
        }
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!("pane-confirmed={}", self.pane_messages);
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

struct ConfirmFloatFixture {
    float_messages: u32,
}

impl View for ConfirmFloatFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "confirm-float".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "confirm-float".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('c')
        {
            cx.act(Action::Confirm {
                text: "confirm float message".to_string(),
                yes: vec![Action::Message {
                    value: json!({"kind": "float-confirmed"}),
                }],
            });
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        if value.get("kind").and_then(Value::as_str) == Some("float-confirmed") {
            self.float_messages += 1;
        }
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!("float-confirmed={}", self.float_messages);
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

#[test]
fn confirm_yes_over_a_float_closes_confirm_and_routes_message_to_the_underlying_float() {
    let mut r = Registry::new();
    r.view("confirm-pane", |_| {
        Box::new(ConfirmPaneFixture { pane_messages: 0 })
    });
    r.view("confirm-float", |_| {
        Box::new(ConfirmFloatFixture { float_messages: 0 })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "confirm-pane".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "f");
    assert!(app.has_float(), "custom float should open");
    press(&mut app, "c");
    app.handle_input(key_event(KeyCode::Enter));

    assert!(
        app.has_float(),
        "the underlying custom float should remain open"
    );
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("float-confirmed=1"),
        "confirm callback should message the underlying float:\n{screen}"
    );
}

#[test]
fn confirm_cancel_closes_without_running_yes_actions() {
    let mut r = Registry::new();
    r.view("confirm-pane", |_| {
        Box::new(ConfirmPaneFixture { pane_messages: 0 })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "confirm-pane".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "c");
    assert!(app.has_float(), "confirm should open");
    app.handle_input(key_event(KeyCode::Esc));

    assert!(!app.has_float(), "Esc should close confirm");
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("pane-confirmed=0"),
        "cancel must not run yes actions:\n{screen}"
    );
}

struct PromptOpenFixture;

impl View for PromptOpenFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "prompt-open".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "prompt-open".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('r')
        {
            cx.act(Action::Prompt {
                label: "PR number or URL".to_string(),
                initial: String::new(),
                run: Box::new(|_| {
                    vec![Action::Open {
                        spec: ViewSpec {
                            kind: "prompt-opened".to_string(),
                            arg: Value::Null,
                        },
                        place: Place::Current,
                    }]
                }),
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

struct PromptOpenedFixture;

impl View for PromptOpenedFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "prompt-opened".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "prompt-opened".to_string()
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
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        buf.set_string(
            area.x,
            area.y,
            "prompt-opened",
            ratatui::style::Style::default(),
        );
        None
    }
}

#[test]
fn prompt_enter_closes_before_open_current_replaces_the_underlying_pane() {
    let mut r = Registry::new();
    r.view("prompt-open", |_| Box::new(PromptOpenFixture));
    r.view("prompt-opened", |_| Box::new(PromptOpenedFixture));
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "prompt-open".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "r");
    type_text(&mut app, "42");
    app.handle_input(key_event(KeyCode::Enter));

    assert!(!app.has_float(), "prompt should close after Enter");
    let screen = app.screen(40, 10).join("\n");
    assert!(
        screen.contains("prompt-opened"),
        "open current from prompt callback should replace the pane:\n{screen}"
    );
}

struct LeaseChainFixture {
    branch: Option<String>,
}

impl View for LeaseChainFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "lease-chain".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "lease-chain".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('l')
        {
            cx.act(Action::Prompt {
                label: "Branch to push".to_string(),
                initial: String::new(),
                run: Box::new(|branch| {
                    vec![Action::Pick {
                        title: "Push mode".to_string(),
                        items: vec![
                            PickItem {
                                label: "Push with upstream".to_string(),
                                detail: String::new(),
                                actions: vec![],
                            },
                            PickItem {
                                label: "Force push with lease".to_string(),
                                detail: "Requires confirmation".to_string(),
                                actions: vec![Action::Confirm {
                                    text: "Force push with lease?".to_string(),
                                    yes: vec![Action::Message {
                                        value: json!({"lease_branch": branch}),
                                    }],
                                }],
                            },
                        ],
                    }]
                }),
            });
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        self.branch = value
            .get("lease_branch")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!(
            "lease-branch={}",
            self.branch.clone().unwrap_or_else(|| "none".to_string())
        );
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

#[test]
fn chained_prompt_pick_confirm_routes_force_with_lease_confirmation_to_the_pane() {
    let mut r = Registry::new();
    r.view("lease-chain", |_| {
        Box::new(LeaseChainFixture { branch: None })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "lease-chain".to_string(),
            arg: Value::Null,
        },
        50,
        12,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "l");
    type_text(&mut app, "feature/lease");
    app.handle_input(key_event(KeyCode::Enter));
    app.handle_input(key_event(KeyCode::Down));
    app.handle_input(key_event(KeyCode::Enter));
    app.handle_input(key_event(KeyCode::Enter));

    assert!(!app.has_float(), "all chained floats should be closed");
    let screen = app.screen(50, 12).join("\n");
    assert!(
        screen.contains("lease-branch=feature/lease"),
        "force-with-lease confirmation should carry the branch through the chain:\n{screen}"
    );
}

struct GitStatusProjectFixture {
    project: String,
    last_project_message: Option<String>,
}

impl View for GitStatusProjectFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "git-status".to_string(),
            arg: json!({"project": self.project}),
        }
    }
    fn title(&self) -> String {
        format!("git-status {}", self.project)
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
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        self.last_project_message = value
            .get("project")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = format!(
            "project-msg={}",
            self.last_project_message
                .clone()
                .unwrap_or_else(|| "none".to_string())
        );
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn project_chained_command(cx: &mut Cx) {
    let project = cx
        .project()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "none".to_string());
    cx.act(Action::Prompt {
        label: "Project command".to_string(),
        initial: String::new(),
        run: Box::new(move |_| {
            vec![Action::Message {
                value: json!({"project": project}),
            }]
        }),
    });
}

#[test]
fn git_status_project_is_available_to_a_chained_global_command() {
    let mut r = Registry::new();
    r.view("git-status", |arg| {
        Box::new(GitStatusProjectFixture {
            project: arg
                .get("project")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            last_project_message: None,
        })
    });
    r.bind(Binding {
        keys: "x",
        label: "project chain",
        command: "project.chain",
    });
    r.global("project.chain", project_chained_command);

    let mut app = App::new(
        r,
        ViewSpec {
            kind: "git-status".to_string(),
            arg: json!({"project": "p-1"}),
        },
        50,
        12,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "SPC x");
    type_text(&mut app, "ignored");
    app.handle_input(key_event(KeyCode::Enter));

    let screen = app.screen(50, 12).join("\n");
    assert!(
        screen.contains("project-msg=p-1"),
        "the chained command should receive project context from git-status:\n{screen}"
    );
}

#[test]
fn close_others_in_project_uses_project_argument_for_non_project_specs() {
    let mut r = Registry::new();
    r.view("git-status", |arg| {
        Box::new(GitStatusProjectFixture {
            project: arg
                .get("project")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            last_project_message: None,
        })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "git-status".to_string(),
            arg: json!({"project": "p-1"}),
        },
        50,
        12,
        leader(),
    )
    .expect("view registered");

    press(&mut app, "C-w v");
    assert_eq!(app.pane_count(), 2, "split should create two panes");
    press(&mut app, "SPC k p");
    assert_eq!(
        app.pane_count(),
        1,
        "close others in project should keep only the focused project pane"
    );
}

// -- item 5f: a Place::Float view that does not handle Esc itself still closes on Esc --

struct DumbFloatFixture;

impl View for DumbFloatFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "dumb-float".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "dumb-float".to_string()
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

struct FloatOpenerFixture;

impl View for FloatOpenerFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "float-opener".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "float-opener".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('f')
        {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: "dumb-float".to_string(),
                    arg: Value::Null,
                },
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

#[test]
fn a_float_that_does_not_handle_esc_itself_still_closes_on_esc() {
    let mut r = Registry::new();
    r.view("float-opener", |_| Box::new(FloatOpenerFixture));
    r.view("dumb-float", |_| Box::new(DumbFloatFixture));
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "float-opener".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");
    press(&mut app, "f");
    assert!(app.has_float());
    app.handle_input(key_event(KeyCode::Esc));
    assert!(
        !app.has_float(),
        "Esc should close a float even if its view ignores the key"
    );
}

// -- item 5g: a Notice is shown, then disappears --

struct NoticeFixture;

impl View for NoticeFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "notice-src".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "notice-src".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('n')
        {
            cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "hello-notice".to_string(),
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
fn a_notice_is_visible_then_disappears() {
    let mut r = Registry::new();
    r.view("notice-src", |_| Box::new(NoticeFixture));
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "notice-src".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("view registered");
    app.set_notice_duration_ms(50);
    press(&mut app, "n");
    let shown = app.screen(40, 10).join("\n");
    assert!(shown.contains("hello-notice"), "screen was:\n{shown}");
    std::thread::sleep(std::time::Duration::from_millis(80));
    let gone = app.screen(40, 10).join("\n");
    assert!(
        !gone.contains("hello-notice"),
        "the notice should have expired:\n{gone}"
    );
}

// -- item 5j: mouse events carry coordinates relative to the pane under the cursor --

struct MouseFixture {
    name: &'static str,
    last_mouse: Option<(u16, u16)>,
    open_other: bool,
}

impl View for MouseFixture {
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
        match ev {
            InputEvent::Mouse { row, col, .. } => {
                self.last_mouse = Some((*row, *col));
                Handled::Yes
            }
            InputEvent::Key { key } if key.code == KeyCode::Char('o') && self.open_other => {
                cx.act(Action::Open {
                    spec: ViewSpec {
                        kind: "mouse-b".to_string(),
                        arg: Value::Null,
                    },
                    place: Place::VSplit,
                });
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, _value: Value, _cx: &mut Cx) {}
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = match self.last_mouse {
            Some((r, c)) => format!("{}:mouse={r},{c}", self.name),
            None => format!("{}:mouse=none", self.name),
        };
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

#[test]
fn a_mouse_event_is_translated_to_the_coordinates_of_the_pane_under_it() {
    let mut r = Registry::new();
    r.view("mouse-a", |_| {
        Box::new(MouseFixture {
            name: "mouse-a",
            last_mouse: None,
            open_other: true,
        })
    });
    r.view("mouse-b", |_| {
        Box::new(MouseFixture {
            name: "mouse-b",
            last_mouse: None,
            open_other: false,
        })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "mouse-a".to_string(),
            arg: Value::Null,
        },
        60,
        10,
        leader(),
    )
    .expect("view registered");
    press(&mut app, "o"); // mouse-a | mouse-b side by side, each ~30 wide
    // Click well inside the right-hand pane (mouse-b), far from its absolute column.
    app.handle_input(InputEvent::Mouse {
        kind: gakode_core::MouseKind::Down,
        button: gakode_core::MouseButton::Left,
        row: 5,
        col: 50,
        mods: Mods::default(),
    });
    let screen = app.screen(60, 10).join("\n");
    assert!(
        screen.contains("mouse-a:mouse=none"),
        "the other pane must not see the click:\n{screen}"
    );
    assert!(
        !screen.contains("mouse-b:mouse=none"),
        "mouse-b must have received the click:\n{screen}"
    );
    assert!(
        !screen.contains("mouse-b:mouse=5,50"),
        "coordinates must be pane-relative, not absolute:\n{screen}"
    );

    // A drag that leaves mouse-b, and its release, still belong to mouse-b.
    for kind in [gakode_core::MouseKind::Drag, gakode_core::MouseKind::Up] {
        app.handle_input(InputEvent::Mouse {
            kind,
            button: gakode_core::MouseButton::Left,
            row: 9,
            col: 3,
            mods: Mods::default(),
        });
        let screen = app.screen(60, 10).join("\n");
        assert!(screen.contains("mouse-a:mouse=none"), "{kind:?}:\n{screen}");
        assert!(screen.contains("mouse-b:mouse=5,0"), "{kind:?}:\n{screen}");
    }
}

// -- item 5l: wide characters and tiny terminals do not panic --

struct WideFixture;

impl View for WideFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "wide".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "日本語のとても長いタイトル".to_string()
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
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        buf.set_string(
            area.x,
            area.y,
            "\u{2603}\u{1f389}\u{4e2d}\u{6587}",
            ratatui::style::Style::default(),
        );
        None
    }
}

#[test]
fn a_tiny_terminal_with_wide_characters_does_not_panic() {
    let mut r = Registry::new();
    r.view("wide", |_| Box::new(WideFixture));
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "wide".to_string(),
            arg: Value::Null,
        },
        1,
        1,
        leader(),
    )
    .expect("view registered");
    let _ = app.screen(1, 1);
    app.resize(0, 0);
    let _ = app.screen(0, 0);
    app.resize(2, 2);
    let _ = app.screen(2, 2);
}

// -- a popup float overrides `float_size`, other floats keep the (60, 50) default --

struct FloatSizeOpenerFixture;

impl View for FloatSizeOpenerFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "float-size-opener".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "float-size-opener".to_string()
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
        let kind = match key.code {
            KeyCode::Char('o') => "plain-float",
            KeyCode::Char('p') => "big-float",
            _ => return Handled::No,
        };
        cx.act(Action::Open {
            spec: ViewSpec {
                kind: kind.to_string(),
                arg: Value::Null,
            },
            place: Place::Float,
        });
        Handled::Yes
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

/// Records the last `{"area":...}` message and the last mouse event's (already
/// translated) coordinates, renders both, and reports `big`'s (95, 90) as its
/// `float_size` or otherwise the (60, 50) trait default.
struct FloatSizeFixture {
    name: &'static str,
    big: bool,
    last_area: Option<(u64, u64)>,
    last_mouse: Option<(u16, u16)>,
}

impl View for FloatSizeFixture {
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
    fn input(&mut self, ev: &InputEvent, _cx: &mut Cx) -> Handled {
        if let InputEvent::Mouse { row, col, .. } = ev {
            self.last_mouse = Some((*row, *col));
            return Handled::Yes;
        }
        Handled::No
    }
    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        if let Some(area) = value.get("area") {
            let cols = area.get("cols").and_then(|v| v.as_u64()).unwrap_or(0);
            let rows = area.get("rows").and_then(|v| v.as_u64()).unwrap_or(0);
            self.last_area = Some((cols, rows));
        }
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        let text = match (self.last_area, self.last_mouse) {
            (Some((c, r)), Some((mr, mc))) => format!("{}:{c}x{r}:m{mr},{mc}", self.name),
            (Some((c, r)), None) => format!("{}:{c}x{r}", self.name),
            (None, _) => format!("{}:none", self.name),
        };
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
    fn float_size(&self) -> (u16, u16) {
        if self.big { (95, 90) } else { (60, 50) }
    }
}

#[test]
fn a_popup_uses_95_by_90_and_other_floats_60_by_50() {
    let mut r = Registry::new();
    r.view("float-size-opener", |_| Box::new(FloatSizeOpenerFixture));
    r.view("plain-float", |_| {
        Box::new(FloatSizeFixture {
            name: "plain-float",
            big: false,
            last_area: None,
            last_mouse: None,
        })
    });
    r.view("big-float", |_| {
        Box::new(FloatSizeFixture {
            name: "big-float",
            big: true,
            last_area: None,
            last_mouse: None,
        })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "float-size-opener".to_string(),
            arg: Value::Null,
        },
        40,
        20,
        leader(),
    )
    .expect("views registered");

    press(&mut app, "o");
    assert!(app.has_float());
    let screen = app.screen(40, 20);
    assert!(
        screen.iter().any(|l| l.contains("plain-float:24x10")),
        "a float without its own float_size is 60% by 50% of 40x20: {screen:?}"
    );
    app.handle_input(key_event(KeyCode::Esc));
    assert!(!app.has_float());

    press(&mut app, "p");
    assert!(app.has_float());
    // centered_rect(40x20, 95, 90) is 38x18 at (1, 1).
    app.handle_input(InputEvent::Mouse {
        kind: MouseKind::Down,
        button: MouseButton::Left,
        row: 5,
        col: 10,
        mods: Mods::default(),
    });
    let screen = app.screen(40, 20);
    assert!(
        screen.iter().any(|l| l.contains("big-float:38x18:m4,9")),
        "a popup is 95% by 90% of 40x20, and mouse coordinates are relative to its own area: {screen:?}"
    );
}

// -- a float that closes itself leaves a float stacked above it open --

struct FloatAOpenerFixture;

impl View for FloatAOpenerFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "float-a-opener".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "float-a-opener".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('a')
        {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: "float-a".to_string(),
                    arg: Value::Null,
                },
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

/// A float that opens `opens` (stacked above it, while still the one underneath) on `b`,
/// and closes itself (`Action::CloseWindow`) once a pushed `Overview` names a project
/// matching `close_marker` - standing in for a popup closing itself on a clean exit.
struct SelfClosingFloatFixture {
    kind: &'static str,
    close_marker: &'static str,
    opens: Option<&'static str>,
}

impl View for SelfClosingFloatFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: self.kind.to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        self.kind.to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    /// Marks that this view's `close()` ran, via a request tagged with its own `kind`,
    /// so a test can tell which of two stacked floats actually closed.
    fn close(&mut self, cx: &mut Cx) {
        cx.request(ClientRequest::ChatUnwatch {
            chat: ChatId::from(self.kind),
        });
    }
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if let InputEvent::Key { key } = ev
            && key.code == KeyCode::Char('b')
            && let Some(target) = self.opens
        {
            cx.act(Action::Open {
                spec: ViewSpec {
                    kind: target.to_string(),
                    arg: Value::Null,
                },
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
    fn push(&mut self, push: &Push, cx: &mut Cx) {
        if let Push::Overview { overview } = push
            && overview
                .projects
                .iter()
                .any(|p| p.name == self.close_marker)
        {
            cx.act(Action::CloseWindow);
        }
    }
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
        buf.set_string(area.x, area.y, self.kind, ratatui::style::Style::default());
        None
    }
}

#[test]
fn a_float_closing_itself_leaves_the_one_above_open() {
    let mut r = Registry::new();
    r.view("float-a-opener", |_| Box::new(FloatAOpenerFixture));
    r.view("float-a", |_| {
        Box::new(SelfClosingFloatFixture {
            kind: "float-a",
            close_marker: "CLOSE-A",
            opens: Some("float-b"),
        })
    });
    r.view("float-b", |_| {
        Box::new(SelfClosingFloatFixture {
            kind: "float-b",
            close_marker: "CLOSE-B",
            opens: None,
        })
    });
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "float-a-opener".to_string(),
            arg: Value::Null,
        },
        40,
        10,
        leader(),
    )
    .expect("views registered");

    press(&mut app, "a");
    press(&mut app, "b");
    assert!(app.has_float());
    app.take_outbox();

    // This reaches both floats; only `float-a` matches its own marker and closes itself.
    app.push(Push::Overview {
        overview: Overview {
            projects: vec![project_summary("CLOSE-A", ProjectState::Ready)],
            ..Overview::default()
        },
    });

    let closed: Vec<String> = app
        .take_outbox()
        .into_iter()
        .filter_map(|(_, r)| match r {
            ClientRequest::ChatUnwatch { chat } => Some(chat.as_str().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(closed, vec!["float-a"], "only float-a's close() ran");

    assert!(app.has_float(), "float-b stays open");
    let screen = app.screen(40, 10);
    assert!(
        screen.iter().any(|l| l.contains("float-b")),
        "the float stacked above the one that closed is still the one shown: {screen:?}"
    );
}

// -- `App::enqueue` counts `ChatWatch`/`ChatUnwatch` and drops a non-final unwatch --

struct WatchFixture;

impl View for WatchFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "watch-src".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "watch-src".to_string()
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
        match key.code {
            KeyCode::Char('w') => {
                cx.request(ClientRequest::ChatWatch {
                    chat: ChatId::from("c-1"),
                });
                Handled::Yes
            }
            KeyCode::Char('u') => {
                cx.request(ClientRequest::ChatUnwatch {
                    chat: ChatId::from("c-1"),
                });
                Handled::Yes
            }
            _ => Handled::No,
        }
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
fn unwatch_is_sent_only_for_the_last_watcher() {
    let mut r = Registry::new();
    r.view("watch-src", |_| Box::new(WatchFixture));
    let mut app = App::new(
        r,
        ViewSpec {
            kind: "watch-src".to_string(),
            arg: Value::Null,
        },
        20,
        6,
        leader(),
    )
    .expect("view registered");
    app.take_outbox();

    press(&mut app, "w");
    press(&mut app, "w");
    let sent = app.take_outbox();
    let watches = sent
        .iter()
        .filter(|(_, r)| matches!(r, ClientRequest::ChatWatch { chat } if chat.as_str() == "c-1"))
        .count();
    assert_eq!(watches, 2, "every ChatWatch is forwarded");

    press(&mut app, "u");
    let sent = app.take_outbox();
    assert!(
        !sent
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::ChatUnwatch { .. })),
        "the first unwatch is dropped while another watcher remains"
    );

    press(&mut app, "u");
    let sent = app.take_outbox();
    assert!(
        sent.iter().any(
            |(_, r)| matches!(r, ClientRequest::ChatUnwatch { chat } if chat.as_str() == "c-1")
        ),
        "the last unwatch is forwarded"
    );
}
