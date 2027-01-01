use std::str::FromStr;

use gakode_contracts::{Catalog, ClientRequest, ClientResult, Overview, Push};
use gakode_core::{InputEvent, Key};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::screen::buffer_to_lines;
use crate::theme::Theme;
use crate::view::{Action, CommandFn, Cx, Handled, View};

/// Drives a single `View` directly, without windows or leader keys, for the behavioural
/// tests of the views that use it (IF-16).
pub struct Harness {
    view: Box<dyn View>,
    overview: Overview,
    catalog: Catalog,
    next_tag: u64,
    pending_actions: Vec<Action>,
    pending_requests: Vec<(u64, ClientRequest)>,
    theme: Theme,
    cols: u16,
    rows: u16,
}

impl Harness {
    pub fn new(view: Box<dyn View>, cols: u16, rows: u16) -> Self {
        let mut harness = Harness {
            view,
            overview: Overview::default(),
            catalog: Catalog::default(),
            next_tag: 1,
            pending_actions: Vec::new(),
            pending_requests: Vec::new(),
            theme: Theme::default(),
            cols,
            rows,
        };
        harness.with_cx(|view, cx| view.open(cx));
        let area = serde_json::json!({ "area": { "cols": cols, "rows": rows } });
        harness.with_cx(|view, cx| view.message(area, cx));
        harness
    }

    fn with_cx<R>(&mut self, f: impl FnOnce(&mut Box<dyn View>, &mut Cx) -> R) -> R {
        let mut cx = Cx::new(&self.overview, &self.catalog, None, &mut self.next_tag);
        let result = f(&mut self.view, &mut cx);
        self.pending_actions.append(&mut cx.actions);
        self.pending_requests.append(&mut cx.requests);
        result
    }

    pub fn overview(&mut self, o: Overview) {
        self.overview = o;
    }

    pub fn catalog(&mut self, c: Catalog) {
        self.catalog = c;
    }

    pub fn key(&mut self, keys: &str) {
        for tok in keys.split_whitespace() {
            let key = Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token: {tok}"));
            let ev = InputEvent::Key { key };
            self.with_cx(|view, cx| {
                view.input(&ev, cx);
            });
        }
    }

    pub fn input(&mut self, ev: InputEvent) {
        self.with_cx(|view, cx| view.input(&ev, cx));
    }

    pub fn push(&mut self, p: Push) {
        self.with_cx(|view, cx| view.push(&p, cx));
    }

    pub fn respond(&mut self, tag: u64, r: ClientResult) {
        self.with_cx(|view, cx| view.response(tag, &r, cx));
    }

    /// Calls the view's own `command(id)` directly, since the Harness has no `Registry`
    /// to route a key binding's command through.
    pub fn command(&mut self, id: &str) -> Handled {
        self.with_cx(|view, cx| view.command(id, cx))
    }

    /// Calls the view's own `message(value)` directly.
    pub fn message(&mut self, value: serde_json::Value) {
        self.with_cx(|view, cx| view.message(value, cx));
    }

    /// Runs a global command function directly (the same `fn(&mut Cx)` a test's crate
    /// registers via `Registry::global`), since the Harness has no `Registry` either.
    pub fn global(&mut self, f: CommandFn) {
        self.with_cx(|_view, cx| f(cx));
    }

    pub fn requests(&mut self) -> Vec<(u64, ClientRequest)> {
        std::mem::take(&mut self.pending_requests)
    }

    pub fn actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.pending_actions)
    }

    pub fn screen(&mut self) -> Vec<String> {
        let area = Rect::new(0, 0, self.cols, self.rows);
        let mut buf = Buffer::empty(area);
        let rendercx = crate::view::RenderCx {
            theme: &self.theme,
            focused: true,
            overview: &self.overview,
            now: 0,
        };
        self.view.render(area, &mut buf, &rendercx);
        buffer_to_lines(&buf, area)
    }
}
