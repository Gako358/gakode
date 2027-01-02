use std::collections::HashMap;
use std::str::FromStr;

use gakode_contracts::{Catalog, ClientRequest, ClientResult, Overview};
use gakode_core::{ChatId, InputEvent, Key, ProjectId, TermId};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

use crate::theme::Theme;

#[derive(Clone, Debug, PartialEq)]
pub struct ViewSpec {
    pub kind: String,
    pub arg: Value,
}

impl ViewSpec {
    pub fn overview() -> Self {
        ViewSpec {
            kind: "overview".to_string(),
            arg: Value::Null,
        }
    }
    pub fn project(id: &ProjectId) -> Self {
        ViewSpec {
            kind: "project".to_string(),
            arg: serde_json::json!({ "project": id.as_str() }),
        }
    }
    pub fn chat(id: &ChatId) -> Self {
        ViewSpec {
            kind: "chat".to_string(),
            arg: serde_json::json!({ "chat": id.as_str() }),
        }
    }
    pub fn term(id: &TermId) -> Self {
        ViewSpec {
            kind: "term".to_string(),
            arg: serde_json::json!({ "term": id.as_str() }),
        }
    }
    /// A terminal opened as a large float, closed by `TermView` itself on a clean exit.
    pub fn popup(id: &TermId) -> Self {
        ViewSpec {
            kind: "term".to_string(),
            arg: serde_json::json!({ "term": id.as_str(), "popup": true }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handled {
    Yes,
    No,
}

/// Text: SPC types a space. Raw: only terminalLeader is intercepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Normal,
    Text,
    Raw,
}

pub trait View {
    fn spec(&self) -> ViewSpec;
    fn title(&self) -> String;
    fn capture(&self) -> Capture;
    fn open(&mut self, cx: &mut Cx);
    fn close(&mut self, cx: &mut Cx);
    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled;
    fn command(&mut self, id: &str, cx: &mut Cx) -> Handled;
    fn message(&mut self, value: Value, cx: &mut Cx);
    fn push(&mut self, push: &gakode_contracts::Push, cx: &mut Cx);
    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx);
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)>;
    /// Percent of the whole screen used when the view is opened as a float.
    fn float_size(&self) -> (u16, u16) {
        (60, 50)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Current,
    Split,
    VSplit,
    Float,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Nothing,
    Open {
        place: Place,
    },
    /// Opens a `ClientResponse::Term` as a float with `ViewSpec::popup`.
    Popup,
}

pub struct PickItem {
    pub label: String,
    pub detail: String,
    pub actions: Vec<Action>,
}

pub enum Action {
    Open {
        spec: ViewSpec,
        place: Place,
    },
    CloseWindow,
    Notice {
        level: gakode_contracts::NoticeLevel,
        text: String,
    },
    Pick {
        title: String,
        items: Vec<PickItem>,
    },
    Prompt {
        label: String,
        initial: String,
        run: Box<dyn FnOnce(String) -> Vec<Action> + Send>,
    },
    /// Like `Prompt`, but TAB completes directory paths.
    DirectoryPrompt {
        label: String,
        run: Box<dyn FnOnce(String) -> Vec<Action> + Send>,
    },
    Confirm {
        text: String,
        yes: Vec<Action>,
    },
    Request {
        req: ClientRequest,
        then: Then,
    },
    Message {
        value: Value,
    },
    Clipboard {
        text: String,
    },
    Command {
        id: String,
    },
    Detach,
    Redraw,
}

/// Built by the app for each dispatch into a view. Actions and requests queued through
/// `act`/`request` are drained and applied once the dispatching call returns.
pub struct Cx<'a> {
    overview: &'a Overview,
    catalog: &'a Catalog,
    project: Option<&'a ProjectId>,
    pub(crate) actions: Vec<Action>,
    pub(crate) requests: Vec<(u64, ClientRequest)>,
    next_tag: &'a mut u64,
}

impl<'a> Cx<'a> {
    pub(crate) fn new(
        overview: &'a Overview,
        catalog: &'a Catalog,
        project: Option<&'a ProjectId>,
        next_tag: &'a mut u64,
    ) -> Self {
        Cx {
            overview,
            catalog,
            project,
            actions: Vec::new(),
            requests: Vec::new(),
            next_tag,
        }
    }

    pub fn request(&mut self, req: ClientRequest) -> u64 {
        let tag = *self.next_tag;
        *self.next_tag += 1;
        self.requests.push((tag, req));
        tag
    }

    pub fn act(&mut self, action: Action) {
        self.actions.push(action);
    }

    pub fn overview(&self) -> &Overview {
        self.overview
    }

    pub fn catalog(&self) -> &Catalog {
        self.catalog
    }

    pub fn project(&self) -> Option<&ProjectId> {
        self.project
    }
}

pub struct RenderCx<'a> {
    pub theme: &'a Theme,
    pub focused: bool,
    pub overview: &'a Overview,
    pub now: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub keys: &'static str,
    pub label: &'static str,
    pub command: &'static str,
}

pub type ViewFactory = fn(&Value) -> Box<dyn View>;
pub type CommandFn = fn(&mut Cx);

pub(crate) fn parse_sequence(keys: &str) -> Vec<Key> {
    keys.split_whitespace()
        .map(|tok| {
            Key::from_str(tok).unwrap_or_else(|_| panic!("invalid key token in binding: {tok}"))
        })
        .collect()
}

pub(crate) enum Match<'a> {
    Exact(&'a Binding),
    Partial(Vec<&'a Binding>),
    None,
}

pub struct Registry {
    views: HashMap<&'static str, ViewFactory>,
    bindings: Vec<(Binding, Vec<Key>)>,
    globals: HashMap<&'static str, CommandFn>,
}

impl Registry {
    pub fn new() -> Self {
        let mut registry = Registry {
            views: HashMap::new(),
            bindings: Vec::new(),
            globals: HashMap::new(),
        };
        registry.register_window_keys();
        registry
    }

    pub fn view(&mut self, kind: &'static str, f: ViewFactory) {
        self.views.insert(kind, f);
    }

    pub fn bind(&mut self, b: Binding) {
        let seq = parse_sequence(b.keys);
        if self.bindings.iter().any(|(_, existing)| existing == &seq) {
            panic!("duplicate key binding: {}", b.keys);
        }
        self.bindings.push((b, seq));
    }

    pub fn global(&mut self, command: &'static str, f: CommandFn) {
        self.globals.insert(command, f);
    }

    pub(crate) fn create(&self, spec: &ViewSpec) -> Option<Box<dyn View>> {
        self.views.get(spec.kind.as_str()).map(|f| f(&spec.arg))
    }

    pub(crate) fn global_fn(&self, command: &str) -> Option<CommandFn> {
        self.globals.get(command).copied()
    }

    pub(crate) fn matches<'a>(&'a self, pending: &[Key]) -> Match<'a> {
        let mut exact = None;
        let mut partial = Vec::new();
        for (b, seq) in &self.bindings {
            if seq.len() < pending.len() || &seq[..pending.len()] != pending {
                continue;
            }
            if seq.len() == pending.len() {
                exact = Some(b);
            } else {
                partial.push(b);
            }
        }
        if let Some(b) = exact {
            Match::Exact(b)
        } else if !partial.is_empty() {
            Match::Partial(partial)
        } else {
            Match::None
        }
    }

    /// `Binding.keys` is relative to the leader (IF-16): these are reached as
    /// `SPC w m`/`C-SPC w m`, never as the literal string "SPC w m". `C-w` is a separate,
    /// always-active two-key prefix that `App` handles directly, never through `bind`.
    fn register_window_keys(&mut self) {
        const WINDOW_BINDINGS: &[(&str, &str, &str)] = &[
            ("w m", "Maximize window", "window.maximize"),
            ("w r", "Rotate windows", "window.rotate"),
            ("w t", "Transpose split", "window.transpose"),
            ("w v", "Flip vertical split", "window.flip-v"),
            ("w h", "Flip horizontal split", "window.flip-h"),
            ("w >", "Grow width", "window.grow-width"),
            ("w <", "Shrink width", "window.shrink-width"),
            ("w +", "Grow height", "window.grow-height"),
            ("w -", "Shrink height", "window.shrink-height"),
            ("Backspace", "Close window", "window.close"),
            (
                "k p",
                "Close the project's other windows",
                "window.close-others-in-project",
            ),
            ("q", "Detach", "window.detach"),
            ("ESC", "Scroll and copy", "term.scroll"),
        ];
        for &(keys, label, command) in WINDOW_BINDINGS {
            self.bind(Binding {
                keys,
                label,
                command,
            });
        }
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}
