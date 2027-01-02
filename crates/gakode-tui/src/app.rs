use std::collections::HashMap;
use std::io;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use gakode_contracts::{
    Catalog, ChatPush, ClientRequest, ClientResponse, ClientResult, LiveEvent, NoticeLevel,
    Overview, Push,
};
use gakode_core::{ChatId, InputEvent, Key, Mods, MouseButton, MouseKind, ProjectId};
use ratatui::buffer::Buffer;
use ratatui::layout::{Direction, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::bars;
use crate::client::{Client, ClientError};
use crate::floats::{ConfirmView, PickerView, PromptView};
use crate::screen::buffer_to_lines;
use crate::theme::Theme;
use crate::view::{Action, Cx, Handled, Match, Place, Registry, RenderCx, View, ViewSpec};
use crate::windows::{FocusDir, PaneId, Windows, pane_project};

#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    Detached,
    Disconnected,
}

#[derive(Debug)]
pub enum TuiError {
    Client(ClientError),
    UnknownView(String),
    Io(io::Error),
}

impl std::fmt::Display for TuiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TuiError::Client(e) => write!(f, "{e}"),
            TuiError::UnknownView(kind) => write!(f, "unknown view kind: {kind}"),
            TuiError::Io(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for TuiError {}
impl From<ClientError> for TuiError {
    fn from(e: ClientError) -> Self {
        TuiError::Client(e)
    }
}
impl From<io::Error> for TuiError {
    fn from(e: io::Error) -> Self {
        TuiError::Io(e)
    }
}

#[derive(Clone, Copy)]
enum ActionSource {
    Pane(PaneId),
    Float(usize),
}

#[derive(Clone)]
enum ReqTarget {
    Pane(PaneId),
    Float(u64),
    Focus(FocusSnapshot),
    Then(crate::view::Then),
}

#[derive(Clone, Debug, PartialEq)]
struct FocusSnapshot {
    active: bool,
    chat: Option<ChatId>,
    view: ViewSpec,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn response_spec(value: &ClientResponse) -> Option<ViewSpec> {
    match value {
        ClientResponse::Chat { id } => Some(ViewSpec::chat(id)),
        ClientResponse::Project { id } => Some(ViewSpec::project(id)),
        ClientResponse::Term { id } => Some(ViewSpec::term(id)),
        _ => None,
    }
}

const NOTICE_DURATION_MS: u64 = 4000;

/// Multi-window application state: leader keys, the window tree and floating overlays.
/// `run` drives a real `Client` and terminal over it; `App` itself is plain and testable
/// with a `ratatui::backend::TestBackend` through `screen`.
pub struct App {
    registry: Registry,
    windows: Windows,
    floats: Vec<Box<dyn View>>,
    float_ids: Vec<u64>,
    next_float_id: u64,
    overview: Overview,
    catalog: Catalog,
    theme: Theme,
    next_tag: u64,
    leader: bool,
    pending: Vec<Key>,
    space_key: Key,
    terminal_leader: Key,
    c_w_key: Key,
    window_pending: bool,
    outbox: Vec<(u64, ClientRequest)>,
    pending_requests: HashMap<u64, ReqTarget>,
    /// How many live watchers each chat has, so only the last `ChatUnwatch` is forwarded.
    chat_watch_counts: HashMap<ChatId, u32>,
    notice: Option<(NoticeLevel, String, u64)>,
    notice_duration_ms: u64,
    clipboard: Vec<String>,
    mouse_grab: Option<PaneId>,
    exit: Option<Exit>,
    area: Rect,
    pane_sizes: HashMap<PaneId, (u16, u16)>,
    float_sizes: Vec<(u16, u16)>,
    outer_focus_active: bool,
    last_focus_snapshot: Option<FocusSnapshot>,
    focus_request_in_flight: bool,
}

impl App {
    pub fn new(
        registry: Registry,
        start: ViewSpec,
        cols: u16,
        rows: u16,
        terminal_leader: Key,
    ) -> Result<Self, TuiError> {
        let view = registry
            .create(&start)
            .ok_or_else(|| TuiError::UnknownView(start.kind.clone()))?;
        let mut app = App {
            registry,
            windows: Windows::new(view),
            floats: Vec::new(),
            float_ids: Vec::new(),
            next_float_id: 1,
            overview: Overview::default(),
            catalog: Catalog::default(),
            theme: Theme::default(),
            next_tag: 1,
            leader: false,
            pending: Vec::new(),
            space_key: Key::from_str("SPC").expect("SPC parses"),
            terminal_leader,
            c_w_key: Key::from_str("C-w").expect("C-w parses"),
            window_pending: false,
            outbox: Vec::new(),
            pending_requests: HashMap::new(),
            chat_watch_counts: HashMap::new(),
            notice: None,
            notice_duration_ms: NOTICE_DURATION_MS,
            clipboard: Vec::new(),
            mouse_grab: None,
            exit: None,
            area: Rect::new(0, 0, cols, rows),
            pane_sizes: HashMap::new(),
            float_sizes: Vec::new(),
            outer_focus_active: true,
            last_focus_snapshot: None,
            focus_request_in_flight: false,
        };
        app.open_pane(app.windows.focused_id());
        app.sync_sizes();
        app.queue_focus_request_if_changed();
        Ok(app)
    }

    /// Call on every outer terminal resize; re-sends `{"area":...}` to every pane and
    /// float whose inner size actually changed.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.area = Rect::new(0, 0, cols, rows);
        self.sync_sizes();
    }

    fn sync_sizes(&mut self) {
        let rects = self.windows.layout_rects(main_area(self.area));
        let mut seen = std::collections::HashSet::new();
        for (pid, rect) in rects {
            let inner = Block::default().borders(Borders::ALL).inner(rect);
            let size = (inner.width, inner.height);
            seen.insert(pid);
            if self.pane_sizes.get(&pid) != Some(&size) {
                self.pane_sizes.insert(pid, size);
                self.send_area(ActionSource::Pane(pid), size);
            }
        }
        self.pane_sizes.retain(|pid, _| seen.contains(pid));

        for idx in 0..self.floats.len() {
            let (percent_x, percent_y) = self.floats[idx].float_size();
            let float_area = centered_rect(self.area, percent_x, percent_y);
            let float_size = (float_area.width, float_area.height);
            if self.float_sizes.get(idx).copied() != Some(float_size) {
                if idx < self.float_sizes.len() {
                    self.float_sizes[idx] = float_size;
                } else {
                    self.float_sizes.push(float_size);
                }
                self.send_area(ActionSource::Float(idx), float_size);
            }
        }
        self.float_sizes.truncate(self.floats.len());
    }

    fn send_area(&mut self, source: ActionSource, size: (u16, u16)) {
        let value = serde_json::json!({ "area": { "cols": size.0, "rows": size.1 } });
        match source {
            ActionSource::Pane(pid) => {
                let (_, actions, requests) = {
                    let Some(pane) = self.windows.pane_mut(pid) else {
                        return;
                    };
                    let project = pane_project(&pane.view.spec(), &self.overview);
                    Self::run_in_cx(
                        &self.overview,
                        &self.catalog,
                        project.as_ref(),
                        &mut self.next_tag,
                        |cx| pane.view.message(value, cx),
                    )
                };
                self.drain(
                    ActionSource::Pane(pid),
                    actions,
                    requests,
                    ReqTarget::Pane(pid),
                );
            }
            ActionSource::Float(idx) => {
                let Some(target) = self.float_target(idx) else {
                    return;
                };
                let (_, actions, requests) = {
                    let Some(view) = self.floats.get_mut(idx) else {
                        return;
                    };
                    Self::run_in_cx(
                        &self.overview,
                        &self.catalog,
                        None,
                        &mut self.next_tag,
                        |cx| view.message(value, cx),
                    )
                };
                self.drain(ActionSource::Float(idx), actions, requests, target);
            }
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn set_notice_duration_ms(&mut self, ms: u64) {
        self.notice_duration_ms = ms;
    }

    pub fn overview(&mut self, o: Overview) {
        self.overview = o;
    }

    pub fn catalog(&mut self, c: Catalog) {
        self.catalog = c;
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn exit(&self) -> Option<&Exit> {
        self.exit.as_ref()
    }

    pub fn pane_count(&self) -> usize {
        self.windows.pane_count()
    }

    pub fn is_maximized(&self) -> bool {
        self.windows.is_maximized()
    }

    pub fn has_float(&self) -> bool {
        !self.floats.is_empty()
    }

    /// True while `run_loop`'s `TICK` branch must stay armed: a pane shows a running clock or
    /// spinner, or a notice is shown and must be able to expire.
    pub fn needs_tick(&self) -> bool {
        self.notice.is_some()
            || self.windows.panes().any(|(_, pane)| {
                bars::bar_chat(&pane.view.spec(), &self.overview).is_some_and(bars::clock_running)
            })
    }

    pub fn take_outbox(&mut self) -> Vec<(u64, ClientRequest)> {
        std::mem::take(&mut self.outbox)
    }

    pub fn take_clipboard(&mut self) -> Vec<String> {
        std::mem::take(&mut self.clipboard)
    }

    pub fn screen(&mut self, cols: u16, rows: u16) -> Vec<String> {
        let area = Rect::new(0, 0, cols, rows);
        let mut buf = Buffer::empty(area);
        let _ = self.render_into(area, &mut buf);
        buffer_to_lines(&buf, area)
    }

    fn focused_view_spec(&self) -> Option<ViewSpec> {
        self.windows
            .pane(self.windows.focused_id())
            .map(|pane| pane.view.spec())
    }

    fn focused_chat(spec: &ViewSpec) -> Option<ChatId> {
        if spec.kind != "chat" {
            return None;
        }
        spec.arg
            .get("chat")
            .and_then(serde_json::Value::as_str)
            .map(ChatId::from)
    }

    fn queue_focus_request_if_changed(&mut self) {
        let Some(view) = self.focused_view_spec() else {
            return;
        };
        let snapshot = FocusSnapshot {
            active: self.outer_focus_active,
            chat: Self::focused_chat(&view),
            view,
        };
        if self.last_focus_snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        self.last_focus_snapshot = Some(snapshot.clone());
        if self.focus_request_in_flight {
            return;
        }
        self.send_focus_request(snapshot);
    }

    fn send_focus_request(&mut self, snapshot: FocusSnapshot) {
        let tag = self.next_tag;
        self.next_tag += 1;
        let req = ClientRequest::Focus {
            chat: snapshot.chat.clone(),
            active: snapshot.active,
        };
        self.enqueue(tag, req, ReqTarget::Focus(snapshot));
        self.focus_request_in_flight = true;
    }

    fn run_in_cx<R>(
        overview: &Overview,
        catalog: &Catalog,
        project: Option<&ProjectId>,
        next_tag: &mut u64,
        body: impl FnOnce(&mut Cx) -> R,
    ) -> (R, Vec<Action>, Vec<(u64, ClientRequest)>) {
        let mut cx = Cx::new(overview, catalog, project, next_tag);
        let result = body(&mut cx);
        (result, cx.actions, cx.requests)
    }

    fn open_pane(&mut self, pid: PaneId) {
        let (actions, requests) = {
            let Some(pane) = self.windows.pane_mut(pid) else {
                return;
            };
            let project = pane_project(&pane.view.spec(), &self.overview);
            let (_, a, r) = Self::run_in_cx(
                &self.overview,
                &self.catalog,
                project.as_ref(),
                &mut self.next_tag,
                |cx| pane.view.open(cx),
            );
            (a, r)
        };
        self.drain(
            ActionSource::Pane(pid),
            actions,
            requests,
            ReqTarget::Pane(pid),
        );
    }

    fn new_float_id(&mut self) -> u64 {
        let id = self.next_float_id;
        self.next_float_id += 1;
        id
    }

    fn float_target(&self, idx: usize) -> Option<ReqTarget> {
        self.float_ids.get(idx).copied().map(ReqTarget::Float)
    }

    fn find_float_idx(&self, id: u64) -> Option<usize> {
        self.float_ids.iter().position(|&candidate| candidate == id)
    }

    fn open_float(&mut self, idx: usize) {
        let Some(target) = self.float_target(idx) else {
            return;
        };
        let (actions, requests) = {
            let Some(view) = self.floats.get_mut(idx) else {
                return;
            };
            let (_, a, r) = Self::run_in_cx(
                &self.overview,
                &self.catalog,
                None,
                &mut self.next_tag,
                |cx| view.open(cx),
            );
            (a, r)
        };
        self.drain(ActionSource::Float(idx), actions, requests, target);
    }

    fn push_float(&mut self, view: Box<dyn View>) {
        self.floats.push(view);
        let id = self.new_float_id();
        self.float_ids.push(id);
        self.open_float(self.floats.len() - 1);
        self.sync_sizes();
    }

    fn pop_float(&mut self) {
        if !self.floats.is_empty() {
            self.close_float_action(self.floats.len() - 1);
        }
    }

    /// Closes the float at `idx` regardless of whether it is the topmost one, so a float
    /// that closes itself from underneath another (e.g. a popup that exits) leaves the
    /// one above it open.
    fn close_float_action(&mut self, idx: usize) {
        if idx >= self.floats.len() {
            return;
        }
        let mut view = self.floats.remove(idx);
        self.float_ids.remove(idx);
        if idx < self.float_sizes.len() {
            self.float_sizes.remove(idx);
        }
        let (_, actions, requests) = Self::run_in_cx(
            &self.overview,
            &self.catalog,
            None,
            &mut self.next_tag,
            |cx| view.close(cx),
        );
        let pid = self.windows.focused_id();
        self.drain(
            ActionSource::Pane(pid),
            actions,
            requests,
            ReqTarget::Pane(pid),
        );
    }

    /// The single path every outgoing request takes. Counts each `ChatWatch` and always
    /// forwards it; drops a `ChatUnwatch` while another watch of that chat remains, so one
    /// pane's `TAB` away from a sub-agent does not cut off another pane still showing it.
    fn enqueue(&mut self, tag: u64, req: ClientRequest, target: ReqTarget) {
        match &req {
            ClientRequest::ChatWatch { chat } => {
                *self.chat_watch_counts.entry(chat.clone()).or_insert(0) += 1;
            }
            ClientRequest::ChatUnwatch { chat } => {
                let count = self.chat_watch_counts.entry(chat.clone()).or_insert(0);
                *count = count.saturating_sub(1);
                if *count > 0 {
                    return;
                }
            }
            _ => {}
        }
        self.outbox.push((tag, req));
        self.pending_requests.insert(tag, target);
    }

    fn drain(
        &mut self,
        source: ActionSource,
        actions: Vec<Action>,
        requests: Vec<(u64, ClientRequest)>,
        target: ReqTarget,
    ) {
        for (tag, req) in requests {
            self.enqueue(tag, req, target.clone());
        }
        let mut source = source;
        for action in actions {
            source = self.retarget_source(source);
            self.apply_action(source, action);
        }
    }

    fn retarget_source(&self, source: ActionSource) -> ActionSource {
        match source {
            ActionSource::Pane(_) => source,
            ActionSource::Float(idx) if self.floats.get(idx).is_some() => source,
            ActionSource::Float(_) => self
                .floats
                .len()
                .checked_sub(1)
                .map(ActionSource::Float)
                .unwrap_or_else(|| ActionSource::Pane(self.windows.focused_id())),
        }
    }

    pub fn handle_input(&mut self, ev: InputEvent) {
        if let InputEvent::Focus { gained } = &ev {
            self.outer_focus_active = *gained;
        }

        if let InputEvent::Mouse {
            kind,
            button,
            row,
            col,
            mods,
        } = &ev
        {
            self.handle_mouse(*kind, *button, *row, *col, *mods);
        } else if !self.floats.is_empty() {
            self.dispatch_float(&ev);
        } else if let InputEvent::Key { key } = &ev {
            self.handle_key(*key);
        } else {
            self.dispatch_focused(ev);
        }

        self.queue_focus_request_if_changed();
    }

    /// Routes a mouse event to the pane (or float) under it, translating the coordinates
    /// to be relative to that pane's own drawing area, and focuses that pane. A drag and the
    /// release ending it stay with the pane the button went down in, clamped to its edges.
    fn handle_mouse(
        &mut self,
        kind: MouseKind,
        button: MouseButton,
        row: u16,
        col: u16,
        mods: Mods,
    ) {
        if !self.floats.is_empty() {
            self.mouse_grab = None;
            let (percent_x, percent_y) = self.floats.last().expect("non-empty floats").float_size();
            let float_area = centered_rect(self.area, percent_x, percent_y);
            let ev = InputEvent::Mouse {
                kind,
                button,
                row: row.saturating_sub(float_area.y),
                col: col.saturating_sub(float_area.x),
                mods,
            };
            self.dispatch_float(&ev);
            return;
        }
        let grabbed = match kind {
            MouseKind::Drag => self.mouse_grab,
            MouseKind::Up => self.mouse_grab.take(),
            _ => None,
        }
        .and_then(|grab| {
            self.windows
                .layout_rects(main_area(self.area))
                .into_iter()
                .find(|(pid, _)| *pid == grab)
        });
        let Some((pid, rect)) = grabbed.or_else(|| self.pane_at(row, col)) else {
            return;
        };
        let inner = Block::default().borders(Borders::ALL).inner(rect);
        let (row, col) = if grabbed.is_some() {
            (
                row.min(inner.bottom().saturating_sub(1)),
                col.min(inner.right().saturating_sub(1)),
            )
        } else {
            (row, col)
        };
        if kind == MouseKind::Down {
            self.mouse_grab = Some(pid);
        }
        let ev = InputEvent::Mouse {
            kind,
            button,
            row: row.saturating_sub(inner.y),
            col: col.saturating_sub(inner.x),
            mods,
        };
        self.windows.set_focus(pid);
        self.dispatch_to_pane(pid, ev);
    }

    fn pane_at(&self, row: u16, col: u16) -> Option<(PaneId, Rect)> {
        self.windows
            .layout_rects(main_area(self.area))
            .into_iter()
            .find(|(_, rect)| {
                row >= rect.y
                    && row < rect.y + rect.height
                    && col >= rect.x
                    && col < rect.x + rect.width
            })
    }

    fn focused_capture(&self) -> crate::view::Capture {
        self.windows
            .pane(self.windows.focused_id())
            .expect("focused pane exists")
            .view
            .capture()
    }

    /// `C-w` is a separate, always-active two-key prefix (outside Raw and Text panes,
    /// where it must reach the pane itself, e.g. a shell's readline binding). It never
    /// goes through the leader/`Registry` machinery and never reaches a view.
    fn handle_key(&mut self, key: Key) {
        if self.window_pending {
            self.window_pending = false;
            self.handle_c_w_key(key);
            return;
        }
        let capture = self.focused_capture();
        if !self.leader
            && self.pending.is_empty()
            && capture == crate::view::Capture::Normal
            && key == self.c_w_key
        {
            self.window_pending = true;
            return;
        }

        if !self.leader {
            // SPC (outside Text, i.e. insert mode) and terminalLeader (in a Raw pane)
            // both start the same leader sequence; `Binding.keys` is relative to it.
            let is_trigger = match capture {
                crate::view::Capture::Normal => key == self.space_key,
                crate::view::Capture::Raw => key == self.terminal_leader,
                crate::view::Capture::Text => false,
            };
            if is_trigger {
                self.leader = true;
                self.pending.clear();
            } else {
                self.dispatch_focused(InputEvent::Key { key });
            }
            return;
        }

        // Pressing the Raw pane's own terminalLeader again, right after opening the
        // leader, sends it literally instead of matching a binding (D-18).
        if self.pending.is_empty()
            && capture == crate::view::Capture::Raw
            && key == self.terminal_leader
        {
            self.leader = false;
            self.dispatch_focused(InputEvent::Key { key });
            return;
        }

        let mut seq = self.pending.clone();
        seq.push(key);
        match self.registry.matches(&seq) {
            Match::Exact(b) => {
                let command = b.command.to_string();
                self.leader = false;
                self.pending.clear();
                self.dispatch_command(&command);
            }
            Match::Partial(_) => {
                self.pending = seq;
            }
            Match::None => {
                self.leader = false;
                self.pending.clear();
            }
        }
    }

    fn handle_c_w_key(&mut self, key: Key) {
        let id = match key.code {
            gakode_core::KeyCode::Char('s') => "window.split-h",
            gakode_core::KeyCode::Char('v') => "window.split-v",
            gakode_core::KeyCode::Char('c') => "window.close",
            gakode_core::KeyCode::Char('o') => "window.only",
            gakode_core::KeyCode::Char('h') => "window.focus-left",
            gakode_core::KeyCode::Char('j') => "window.focus-down",
            gakode_core::KeyCode::Char('k') => "window.focus-up",
            gakode_core::KeyCode::Char('l') => "window.focus-right",
            gakode_core::KeyCode::Char('w') => "window.focus-next",
            gakode_core::KeyCode::Char('m') => "window.maximize",
            _ => return,
        };
        self.dispatch_command(id);
    }

    fn dispatch_focused(&mut self, ev: InputEvent) {
        let pid = self.windows.focused_id();
        self.dispatch_to_pane(pid, ev);
    }

    fn dispatch_to_pane(&mut self, pid: PaneId, ev: InputEvent) {
        let (_, actions, requests) = {
            let Some(pane) = self.windows.pane_mut(pid) else {
                return;
            };
            let project = pane_project(&pane.view.spec(), &self.overview);
            Self::run_in_cx(
                &self.overview,
                &self.catalog,
                project.as_ref(),
                &mut self.next_tag,
                |cx| pane.view.input(&ev, cx),
            )
        };
        self.drain(
            ActionSource::Pane(pid),
            actions,
            requests,
            ReqTarget::Pane(pid),
        );
    }

    /// Floats always see every key; an `Esc` they do not handle themselves still closes
    /// the float, so a custom `Place::Float` view does not have to implement that itself.
    fn dispatch_float(&mut self, ev: &InputEvent) {
        let idx = self.floats.len() - 1;
        let Some(target) = self.float_target(idx) else {
            return;
        };
        let (handled, actions, requests) = {
            let view = self.floats.last_mut().expect("non-empty floats");
            Self::run_in_cx(
                &self.overview,
                &self.catalog,
                None,
                &mut self.next_tag,
                |cx| view.input(ev, cx),
            )
        };
        self.drain(ActionSource::Float(idx), actions, requests, target);
        if handled == Handled::No
            && let InputEvent::Key { key } = ev
            && key.code == gakode_core::KeyCode::Esc
            && key.mods == Mods::default()
        {
            self.pop_float();
        }
    }

    fn dispatch_command(&mut self, id: &str) {
        let pid = self.windows.focused_id();
        let (handled, actions, requests) = {
            let pane = self.windows.focused_pane_mut();
            let project = pane_project(&pane.view.spec(), &self.overview);
            Self::run_in_cx(
                &self.overview,
                &self.catalog,
                project.as_ref(),
                &mut self.next_tag,
                |cx| pane.view.command(id, cx),
            )
        };
        self.drain(
            ActionSource::Pane(pid),
            actions,
            requests,
            ReqTarget::Pane(pid),
        );
        if handled == Handled::No
            && !self.handle_window_command(id)
            && let Some(f) = self.registry.global_fn(id)
        {
            let pane = self.windows.pane(pid).expect("focused pane exists");
            let project = pane_project(&pane.view.spec(), &self.overview);
            let (_, actions, requests) = Self::run_in_cx(
                &self.overview,
                &self.catalog,
                project.as_ref(),
                &mut self.next_tag,
                f,
            );
            self.drain(
                ActionSource::Pane(pid),
                actions,
                requests,
                ReqTarget::Pane(pid),
            );
        }
        self.queue_focus_request_if_changed();
    }

    fn handle_window_command(&mut self, id: &str) -> bool {
        match id {
            "window.maximize" => self.windows.toggle_maximize(),
            "window.rotate" => self.windows.rotate(),
            "window.transpose" => self.windows.transpose(),
            "window.flip-v" => self.windows.flip(Direction::Vertical),
            "window.flip-h" => self.windows.flip(Direction::Horizontal),
            "window.grow-width" => self.windows.resize(Direction::Horizontal, true),
            "window.shrink-width" => self.windows.resize(Direction::Horizontal, false),
            "window.grow-height" => self.windows.resize(Direction::Vertical, true),
            "window.shrink-height" => self.windows.resize(Direction::Vertical, false),
            "window.split-h" => self.split_like_focused(Direction::Vertical),
            "window.split-v" => self.split_like_focused(Direction::Horizontal),
            "window.close" => {
                let removed = self.windows.close_focused();
                self.close_views(removed.into_iter().collect());
            }
            "window.only" => {
                let removed = self.windows.only();
                self.close_views(removed);
            }
            "window.focus-left" => self.windows.focus_move(FocusDir::Left),
            "window.focus-right" => self.windows.focus_move(FocusDir::Right),
            "window.focus-up" => self.windows.focus_move(FocusDir::Up),
            "window.focus-down" => self.windows.focus_move(FocusDir::Down),
            "window.focus-next" => self.windows.focus_next(),
            "window.close-others-in-project" => {
                let pid = self.windows.focused_id();
                if let Some(project) = self
                    .windows
                    .pane(pid)
                    .and_then(|p| pane_project(&p.view.spec(), &self.overview))
                {
                    let removed = self
                        .windows
                        .close_others_in_project(&self.overview, &project);
                    self.close_views(removed);
                }
            }
            "window.detach" => self.exit = Some(Exit::Detached),
            _ => return false,
        }
        self.sync_sizes();
        true
    }

    fn show_notice(&mut self, level: NoticeLevel, text: String) {
        self.notice = Some((level, text, now_ms() + self.notice_duration_ms));
    }

    /// Calls `close(cx)` on every view removed from the window tree, per IF-16.
    fn close_views(&mut self, views: Vec<Box<dyn View>>) {
        for mut view in views {
            let project = pane_project(&view.spec(), &self.overview);
            let (_, actions, requests) = Self::run_in_cx(
                &self.overview,
                &self.catalog,
                project.as_ref(),
                &mut self.next_tag,
                |cx| view.close(cx),
            );
            let pid = self.windows.focused_id();
            self.drain(
                ActionSource::Pane(pid),
                actions,
                requests,
                ReqTarget::Pane(pid),
            );
        }
    }

    fn split_like_focused(&mut self, dir: Direction) {
        let pid = self.windows.focused_id();
        let Some(spec) = self.windows.pane(pid).map(|p| p.view.spec()) else {
            return;
        };
        let Some(view) = self.registry.create(&spec) else {
            return;
        };
        let new_id = self.windows.open_split(dir, view);
        self.open_pane(new_id);
    }

    fn apply_action(&mut self, source: ActionSource, action: Action) {
        match action {
            Action::Open { spec, place } => self.open_action(source, spec, place),
            Action::CloseWindow => match source {
                ActionSource::Float(idx) => self.close_float_action(idx),
                ActionSource::Pane(_) => self.close_window_action(),
            },
            Action::Notice { level, text } => self.show_notice(level, text),
            Action::Pick { title, items } => {
                self.push_float(Box::new(PickerView::new(title, items)))
            }
            Action::Prompt {
                label,
                initial,
                run,
            } => self.push_float(Box::new(PromptView::new(label, initial, run))),
            Action::DirectoryPrompt { label, run } => {
                self.push_float(Box::new(PromptView::with_directories(label, run)))
            }
            Action::Confirm { text, yes } => self.push_float(Box::new(ConfirmView::new(text, yes))),
            Action::Request { req, then } => {
                let tag = self.next_tag;
                self.next_tag += 1;
                self.enqueue(tag, req, ReqTarget::Then(then));
            }
            Action::Message { value } => self.message_action(value),
            Action::Clipboard { text } => self.clipboard.push(text),
            Action::Command { id } => self.dispatch_command(&id),
            Action::Detach => self.exit = Some(Exit::Detached),
            Action::Redraw => {}
        }
    }

    fn open_action(&mut self, source: ActionSource, spec: ViewSpec, place: Place) {
        let Some(view) = self.registry.create(&spec) else {
            self.show_notice(NoticeLevel::Warn, format!("unknown view: {}", spec.kind));
            return;
        };
        match place {
            Place::Current => match source {
                ActionSource::Pane(pid) => {
                    if let Some(pane) = self.windows.pane_mut(pid) {
                        let old = std::mem::replace(&mut pane.view, view);
                        self.close_views(vec![old]);
                    }
                    self.windows.set_focus(pid);
                    // The new view's rect is the same size as the old one's, so
                    // `sync_sizes` below would otherwise think nothing changed and
                    // skip sending it the area message it needs to start watching.
                    self.pane_sizes.remove(&pid);
                    self.open_pane(pid);
                }
                ActionSource::Float(idx) => {
                    if let Some(slot) = self.floats.get_mut(idx) {
                        let old = std::mem::replace(slot, view);
                        self.close_views(vec![old]);
                        let new_id = self.new_float_id();
                        if let Some(id) = self.float_ids.get_mut(idx) {
                            *id = new_id;
                        }
                        self.float_sizes.truncate(idx);
                        self.open_float(idx);
                    }
                }
            },
            Place::Split => {
                let pid = self.windows.open_split(Direction::Vertical, view);
                self.open_pane(pid);
            }
            Place::VSplit => {
                let pid = self.windows.open_split(Direction::Horizontal, view);
                self.open_pane(pid);
            }
            Place::Float => self.push_float(view),
        }
        self.sync_sizes();
    }

    fn close_window_action(&mut self) {
        if !self.floats.is_empty() {
            self.pop_float();
        } else {
            let removed = self.windows.close_focused();
            self.close_views(removed.into_iter().collect());
            self.sync_sizes();
        }
    }

    fn message_action(&mut self, value: Value) {
        if !self.floats.is_empty() {
            let idx = self.floats.len() - 1;
            let Some(target) = self.float_target(idx) else {
                return;
            };
            let (_, actions, requests) = {
                let view = self.floats.last_mut().expect("non-empty floats");
                Self::run_in_cx(
                    &self.overview,
                    &self.catalog,
                    None,
                    &mut self.next_tag,
                    |cx| view.message(value, cx),
                )
            };
            self.drain(ActionSource::Float(idx), actions, requests, target);
            return;
        }
        let pid = self.windows.focused_id();
        let (_, actions, requests) = {
            let pane = self.windows.focused_pane_mut();
            let project = pane_project(&pane.view.spec(), &self.overview);
            Self::run_in_cx(
                &self.overview,
                &self.catalog,
                project.as_ref(),
                &mut self.next_tag,
                |cx| pane.view.message(value, cx),
            )
        };
        self.drain(
            ActionSource::Pane(pid),
            actions,
            requests,
            ReqTarget::Pane(pid),
        );
    }

    pub fn push(&mut self, p: Push) {
        if let Push::Overview { overview } = &p {
            self.overview = overview.clone();
        }
        let pane_ids: Vec<PaneId> = self.windows.panes().map(|(id, _)| id).collect();
        for pid in pane_ids {
            let (_, actions, requests) = {
                let Some(pane) = self.windows.pane_mut(pid) else {
                    continue;
                };
                let project = pane_project(&pane.view.spec(), &self.overview);
                Self::run_in_cx(
                    &self.overview,
                    &self.catalog,
                    project.as_ref(),
                    &mut self.next_tag,
                    |cx| pane.view.push(&p, cx),
                )
            };
            self.drain(
                ActionSource::Pane(pid),
                actions,
                requests,
                ReqTarget::Pane(pid),
            );
        }
        // A copy of `float_ids`, not a range over the current length: a float pushed
        // earlier in this loop may close itself (e.g. a popup on a clean exit), shifting
        // every later index, so each iteration re-locates its float by id.
        for id in self.float_ids.clone() {
            let Some(idx) = self.find_float_idx(id) else {
                continue;
            };
            let target = ReqTarget::Float(id);
            let (_, actions, requests) = {
                let view = &mut self.floats[idx];
                Self::run_in_cx(
                    &self.overview,
                    &self.catalog,
                    None,
                    &mut self.next_tag,
                    |cx| view.push(&p, cx),
                )
            };
            self.drain(ActionSource::Float(idx), actions, requests, target);
        }
        self.queue_focus_request_if_changed();
    }

    pub fn complete(&mut self, tag: u64, result: ClientResult) {
        let Some(target) = self.pending_requests.remove(&tag) else {
            return;
        };
        match target {
            ReqTarget::Pane(pid) => {
                let (_, actions, requests) = {
                    let Some(pane) = self.windows.pane_mut(pid) else {
                        return;
                    };
                    let project = pane_project(&pane.view.spec(), &self.overview);
                    Self::run_in_cx(
                        &self.overview,
                        &self.catalog,
                        project.as_ref(),
                        &mut self.next_tag,
                        |cx| pane.view.response(tag, &result, cx),
                    )
                };
                self.drain(
                    ActionSource::Pane(pid),
                    actions,
                    requests,
                    ReqTarget::Pane(pid),
                );
            }
            ReqTarget::Float(id) => {
                let Some(idx) = self.find_float_idx(id) else {
                    return;
                };
                let (_, actions, requests) = {
                    let Some(view) = self.floats.get_mut(idx) else {
                        return;
                    };
                    Self::run_in_cx(
                        &self.overview,
                        &self.catalog,
                        None,
                        &mut self.next_tag,
                        |cx| view.response(tag, &result, cx),
                    )
                };
                self.drain(
                    ActionSource::Float(idx),
                    actions,
                    requests,
                    ReqTarget::Float(id),
                );
            }
            ReqTarget::Focus(sent_snapshot) => {
                self.focus_request_in_flight = false;
                if let ClientResult::Err { error } = &result {
                    self.show_notice(NoticeLevel::Error, format!("{error}"));
                }
                if self.last_focus_snapshot.as_ref() != Some(&sent_snapshot)
                    && let Some(snapshot) = self.last_focus_snapshot.clone()
                {
                    self.send_focus_request(snapshot);
                }
            }
            ReqTarget::Then(then) => match (&result, then) {
                (ClientResult::Ok { value }, crate::view::Then::Open { place }) => {
                    if let Some(spec) = response_spec(value) {
                        let pid = self.windows.focused_id();
                        self.open_action(ActionSource::Pane(pid), spec, place);
                    }
                }
                (
                    ClientResult::Ok {
                        value: ClientResponse::Term { id },
                    },
                    crate::view::Then::Popup,
                ) => {
                    let spec = ViewSpec::popup(id);
                    if let Some(view) = self.registry.create(&spec) {
                        self.push_float(view);
                    }
                }
                (ClientResult::Err { error }, _) => {
                    self.show_notice(NoticeLevel::Error, format!("{error}"));
                }
                _ => {}
            },
        }
        self.queue_focus_request_if_changed();
    }

    /// Returns the absolute cursor position to draw: the topmost float's result if any
    /// float is open (even `None`, which then hides the cursor), otherwise the focused
    /// pane's. A position outside the view's own render rect is dropped.
    fn render_into(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        let inner_area = main_area(area);
        let rects = self.windows.layout_rects(inner_area);
        let focused = self.windows.focused_id();
        let theme = self.theme;
        let mut focused_cursor = None;
        for (pid, rect) in rects {
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            let border_style = if pid == focused {
                Style::default().fg(theme.blue)
            } else {
                Style::default().fg(theme.gray)
            };
            let overview = &self.overview;
            let Some(pane) = self.windows.pane_mut(pid) else {
                continue;
            };
            let block = Block::default()
                .borders(Borders::ALL)
                .title(pane.view.title())
                .border_style(border_style);
            let inner = block.inner(rect);
            block.render(rect, buf);
            let rendercx = RenderCx {
                theme: &theme,
                focused: pid == focused,
                overview,
                now: now_ms(),
            };
            let cursor = pane.view.render(inner, buf, &rendercx);
            if pid == focused {
                focused_cursor = clamp_cursor(cursor, inner);
            }
        }
        let now = now_ms();
        if inner_area != area {
            self.render_bars(area, buf, now);
        }
        if let Some((_, _, until)) = &self.notice
            && now >= *until
        {
            self.notice = None;
        }
        if self.leader {
            self.render_leader_menu(area, buf);
        } else if let Some((_, text, _)) = &self.notice {
            Self::render_status(area, buf, &theme, text);
        }
        let mut float_cursor = None;
        for float in &mut self.floats {
            let (percent_x, percent_y) = float.float_size();
            let float_area = centered_rect(area, percent_x, percent_y);
            Clear.render(float_area, buf);
            let rendercx = RenderCx {
                theme: &theme,
                focused: true,
                overview: &self.overview,
                now: now_ms(),
            };
            let cursor = float.render(float_area, buf, &rendercx);
            float_cursor = clamp_cursor(cursor, float_area);
        }
        if theme.paint_background {
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    if let Some(cell) = buf.cell_mut((x, y)) {
                        if cell.bg == Color::Reset {
                            cell.bg = theme.bg;
                        }
                        if cell.fg == Color::Reset {
                            cell.fg = theme.fg;
                        }
                    }
                }
            }
        }
        if self.floats.is_empty() {
            focused_cursor
        } else {
            float_cursor
        }
    }

    fn render_leader_menu(&self, area: Rect, buf: &mut Buffer) {
        let candidates = match self.registry.matches(&self.pending) {
            Match::Partial(items) => items,
            _ => Vec::new(),
        };
        let text: String = candidates
            .iter()
            .map(|b| {
                let next = b
                    .keys
                    .split_whitespace()
                    .nth(self.pending.len())
                    .unwrap_or("");
                format!("{next} {}  ", b.label)
            })
            .collect();
        Self::render_status(area, buf, &self.theme, &text);
    }

    fn render_status(area: Rect, buf: &mut Buffer, theme: &Theme, text: &str) {
        if area.height == 0 {
            return;
        }
        let rect = Rect {
            x: area.x,
            y: area.y + area.height - 1,
            width: area.width,
            height: 1,
        };
        Clear.render(rect, buf);
        Paragraph::new(text.to_string())
            .style(Style::default().fg(theme.white).bg(theme.bg_alt))
            .render(rect, buf);
    }

    /// Full-width top and bottom rows, following the focused pane even while a float is
    /// open.
    fn render_bars(&self, area: Rect, buf: &mut Buffer, now: u64) {
        let Some(pane) = self.windows.pane(self.windows.focused_id()) else {
            return;
        };
        let spec = pane.view.spec();
        let style = Style::default().fg(self.theme.fg).bg(self.theme.bg_alt);
        let top = bars::top_bar_text(&spec, &self.overview);
        let warning = Line::raw(bars::bottom_bar_warning(&spec, &self.overview));
        let warning_width = (warning.width() as u16).min(area.width);
        let text_width = match warning_width {
            0 => area.width,
            width => area.width.saturating_sub(width + 1),
        };
        let bottom = bars::bottom_line(&spec, &self.overview, now, text_width, &self.theme);
        Paragraph::new(top).style(style).render(
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: 1,
            },
            buf,
        );
        let bottom_row = Rect {
            x: area.x,
            y: area.y + area.height - 1,
            width: area.width,
            height: 1,
        };
        let bottom_bg = if bottom.approval_waiting {
            bars::WAITING_BG
        } else {
            self.theme.bg_alt
        };
        buf.set_style(bottom_row, Style::default().fg(self.theme.fg).bg(bottom_bg));
        Paragraph::new(bottom.path)
            .style(Style::default().fg(self.theme.blue))
            .render(
                Rect {
                    width: text_width,
                    ..bottom_row
                },
                buf,
            );
        let right_width = (bottom.right.width() as u16).min(text_width);
        Paragraph::new(bottom.right).render(
            Rect {
                x: area.x + text_width - right_width,
                width: right_width,
                ..bottom_row
            },
            buf,
        );
        Paragraph::new(warning)
            .style(Style::default().fg(self.theme.red))
            .render(
                Rect {
                    x: area.x + area.width - warning_width,
                    width: warning_width,
                    ..bottom_row
                },
                buf,
            );
    }
}

fn clamp_cursor(cursor: Option<(u16, u16)>, rect: Rect) -> Option<(u16, u16)> {
    cursor.filter(|&(x, y)| {
        x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
    })
}

fn centered_rect(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let width = area.width * percent_x / 100;
    let height = area.height * percent_y / 100;
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

/// The window area with one row reserved at the top and bottom for the status bars;
/// unchanged below 5 rows, where the bars would leave no room for a pane.
fn main_area(area: Rect) -> Rect {
    if area.height >= 5 {
        Rect {
            x: area.x,
            y: area.y + 1,
            width: area.width,
            height: area.height - 2,
        }
    } else {
        area
    }
}

trait TerminalIo {
    fn enter(&mut self) -> io::Result<()>;
    fn leave(&mut self) -> io::Result<()>;
}

struct RealTerminalIo;

fn finish_leave(restore: io::Result<()>, disable_raw: io::Result<()>) -> io::Result<()> {
    restore?;
    disable_raw
}

fn leave_with_best_effort(
    restore: impl FnOnce() -> io::Result<()>,
    disable_raw: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let restore = restore();
    let disable_raw = disable_raw();
    finish_leave(restore, disable_raw)
}

impl TerminalIo for RealTerminalIo {
    fn enter(&mut self) -> io::Result<()> {
        crossterm::terminal::enable_raw_mode()?;
        if let Err(error) = crossterm::execute!(
            io::stdout(),
            crossterm::terminal::EnterAlternateScreen,
            crossterm::event::EnableMouseCapture,
            crossterm::event::EnableFocusChange,
            crossterm::event::EnableBracketedPaste
        ) {
            let _ = leave_with_best_effort(
                || {
                    crossterm::execute!(
                        io::stdout(),
                        crossterm::event::DisableBracketedPaste,
                        crossterm::event::DisableFocusChange,
                        crossterm::event::DisableMouseCapture,
                        crossterm::terminal::LeaveAlternateScreen
                    )
                    .map(|_| ())
                },
                crossterm::terminal::disable_raw_mode,
            );
            return Err(error);
        }
        // Best effort: a terminal without the kitty keyboard protocol ignores this
        // sequence, which is why C-RET needs it (Keys, "dropped").
        let _ = crossterm::execute!(
            io::stdout(),
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        );
        Ok(())
    }
    fn leave(&mut self) -> io::Result<()> {
        let _ = crossterm::execute!(io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
        leave_with_best_effort(
            || {
                crossterm::execute!(
                    io::stdout(),
                    crossterm::event::DisableBracketedPaste,
                    crossterm::event::DisableFocusChange,
                    crossterm::event::DisableMouseCapture,
                    crossterm::terminal::LeaveAlternateScreen
                )
                .map(|_| ())
            },
            crossterm::terminal::disable_raw_mode,
        )
    }
}

struct TerminalGuard<T: TerminalIo> {
    io: T,
    active: bool,
}

impl<T: TerminalIo> TerminalGuard<T> {
    fn engage(mut io: T) -> io::Result<Self> {
        if let Err(error) = io.enter() {
            let _ = io.leave();
            return Err(error);
        }
        Ok(TerminalGuard { io, active: true })
    }
}

impl<T: TerminalIo> Drop for TerminalGuard<T> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.io.leave();
        }
    }
}

fn map_keycode(k: crossterm::event::KeyCode) -> Option<gakode_core::KeyCode> {
    use crossterm::event::KeyCode as CK;
    use gakode_core::KeyCode as GK;
    Some(match k {
        CK::Char(c) => GK::Char(c),
        CK::F(n) => GK::F(n),
        CK::Enter => GK::Enter,
        CK::Esc => GK::Esc,
        CK::Tab => GK::Tab,
        CK::BackTab => GK::BackTab,
        CK::Backspace => GK::Backspace,
        CK::Delete => GK::Delete,
        CK::Insert => GK::Insert,
        CK::Left => GK::Left,
        CK::Right => GK::Right,
        CK::Up => GK::Up,
        CK::Down => GK::Down,
        CK::Home => GK::Home,
        CK::End => GK::End,
        CK::PageUp => GK::PageUp,
        CK::PageDown => GK::PageDown,
        _ => return None,
    })
}

fn map_mods(m: crossterm::event::KeyModifiers) -> gakode_core::Mods {
    use crossterm::event::KeyModifiers as CM;
    gakode_core::Mods {
        ctrl: m.contains(CM::CONTROL),
        alt: m.contains(CM::ALT),
        shift: m.contains(CM::SHIFT),
        logo: m.contains(CM::SUPER),
    }
}

fn translate_event(ev: crossterm::event::Event) -> Option<InputEvent> {
    use crossterm::event::{Event, KeyEventKind, MouseEventKind};
    match ev {
        Event::Key(k) => {
            if k.kind == KeyEventKind::Release {
                return None;
            }
            let code = map_keycode(k.code)?;
            let mut mods = map_mods(k.modifiers);
            // Crossterm reports SHIFT alongside an already-uppercase `Char`; the case
            // already carries it, so drop the flag to match `Key::from_str`'s bindings
            // (same convention as gakode-chatview's `no_ctrl_alt_logo`).
            if let gakode_core::KeyCode::Char(c) = code
                && c.is_alphabetic()
            {
                mods.shift = false;
            }
            Some(InputEvent::Key {
                key: Key { code, mods },
            })
        }
        Event::Paste(text) => Some(InputEvent::Paste { text }),
        Event::Mouse(m) => {
            let kind = match m.kind {
                MouseEventKind::Down(_) => gakode_core::MouseKind::Down,
                MouseEventKind::Up(_) => gakode_core::MouseKind::Up,
                MouseEventKind::Drag(_) => gakode_core::MouseKind::Drag,
                MouseEventKind::Moved => gakode_core::MouseKind::Move,
                MouseEventKind::ScrollUp => gakode_core::MouseKind::ScrollUp,
                MouseEventKind::ScrollDown => gakode_core::MouseKind::ScrollDown,
                _ => return None,
            };
            let button = match m.kind {
                MouseEventKind::Down(b) | MouseEventKind::Up(b) | MouseEventKind::Drag(b) => {
                    match b {
                        crossterm::event::MouseButton::Left => gakode_core::MouseButton::Left,
                        crossterm::event::MouseButton::Middle => gakode_core::MouseButton::Middle,
                        crossterm::event::MouseButton::Right => gakode_core::MouseButton::Right,
                    }
                }
                _ => gakode_core::MouseButton::None,
            };
            Some(InputEvent::Mouse {
                kind,
                button,
                row: m.row,
                col: m.column,
                mods: map_mods(m.modifiers),
            })
        }
        Event::FocusGained => Some(InputEvent::Focus { gained: true }),
        Event::FocusLost => Some(InputEvent::Focus { gained: false }),
        Event::Resize(_, _) => None,
    }
}

/// `keys.terminalLeader` and `theme` from the user's config, falling back to `C-SPC` and
/// the default theme when there is no config file or it fails to load (IF-02).
fn load_ui(paths: &gakode_core::Paths) -> (Key, Theme) {
    match gakode_core::config::Config::load(&paths.config_file) {
        Ok(config) => {
            let theme = config
                .theme
                .as_ref()
                .map(Theme::from_config)
                .unwrap_or_default();
            (config.keys.terminal_leader, theme)
        }
        Err(_) => (
            Key::from_str("C-SPC").expect("C-SPC parses"),
            Theme::default(),
        ),
    }
}

/// A reserved tag for the one-off bootstrap `Catalog` request (and its re-fetch after a
/// reload notice); `App`'s own `Cx::request` tags start at 1 and only ever grow.
const BOOTSTRAP_CATALOG_TAG: u64 = 0;

async fn request_result_from_enqueued(
    rx: tokio::sync::oneshot::Receiver<Result<ClientResponse, gakode_contracts::ServiceError>>,
) -> ClientResult {
    match Client::await_enqueued(rx).await {
        Ok(value) => ClientResult::Ok { value },
        Err(error) => ClientResult::Err { error },
    }
}

fn send_catalog_request(
    client: &Arc<Client>,
    resp_tx: &mpsc::UnboundedSender<(u64, ClientResult)>,
) {
    let client = client.clone();
    let resp_tx = resp_tx.clone();
    let rx = client.enqueue(ClientRequest::Catalog);
    tokio::spawn(async move {
        let _ = resp_tx.send((
            BOOTSTRAP_CATALOG_TAG,
            request_result_from_enqueued(rx).await,
        ));
    });
}

fn submit_outbox(
    app: &mut App,
    client: &Arc<Client>,
    resp_tx: &mpsc::UnboundedSender<(u64, ClientResult)>,
) {
    for (tag, req) in app.take_outbox() {
        let rx = client.enqueue(req);
        let resp_tx = resp_tx.clone();
        tokio::spawn(async move {
            let _ = resp_tx.send((tag, request_result_from_enqueued(rx).await));
        });
    }
}

pub async fn run(client: Client, registry: Registry, start: ViewSpec) -> Result<Exit, TuiError> {
    let (terminal_leader, theme) = gakode_core::Paths::from_env()
        .map(|paths| load_ui(&paths))
        .unwrap_or_else(|_| {
            (
                Key::from_str("C-SPC").expect("C-SPC parses"),
                Theme::default(),
            )
        });

    let backend = ratatui::backend::CrosstermBackend::new(io::stdout());
    let mut terminal = ratatui::Terminal::new(backend)?;
    let size = terminal.size()?;
    let mut app = App::new(registry, start, size.width, size.height, terminal_leader)?;
    app.set_theme(theme);
    let _guard = TerminalGuard::engage(RealTerminalIo)?;

    let (input_tx, input_rx) = mpsc::channel::<InputEvent>(256);
    let (resize_tx, resize_rx) = mpsc::channel::<(u16, u16)>(8);
    tokio::spawn(async move {
        let mut events = crossterm::event::EventStream::new();
        while let Some(result) = events.next().await {
            match result {
                Ok(crossterm::event::Event::Resize(cols, rows)) => {
                    if resize_tx.send((cols, rows)).await.is_err() {
                        break;
                    }
                }
                Ok(e) => {
                    if let Some(input) = translate_event(e)
                        && input_tx.send(input).await.is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    run_loop(&mut terminal, client, app, input_rx, resize_rx).await
}

fn draw<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    app: &mut App,
) -> io::Result<()> {
    terminal.draw(|frame| {
        let cursor = app.render_into(frame.area(), frame.buffer_mut());
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
    })?;
    Ok(())
}

const MAX_PUSH_BATCH: usize = 256;

/// Merges `next` into `last` when both are `Push::Chat` with the same chat id and both
/// carry a `ChatPush::Live` `TextDelta`, or both a `ReasoningDelta`; returns `next`
/// unmerged otherwise. `Push::Term` is never matched here, so its frames are never
/// merged or dropped.
fn merge_push(last: &mut Push, next: Push) -> Option<Push> {
    let same_delta_target = match (&*last, &next) {
        (
            Push::Chat {
                chat: c1,
                item:
                    ChatPush::Live {
                        event: LiveEvent::TextDelta { .. },
                    },
            },
            Push::Chat {
                chat: c2,
                item:
                    ChatPush::Live {
                        event: LiveEvent::TextDelta { .. },
                    },
            },
        ) => c1 == c2,
        (
            Push::Chat {
                chat: c1,
                item:
                    ChatPush::Live {
                        event: LiveEvent::ReasoningDelta { .. },
                    },
            },
            Push::Chat {
                chat: c2,
                item:
                    ChatPush::Live {
                        event: LiveEvent::ReasoningDelta { .. },
                    },
            },
        ) => c1 == c2,
        _ => false,
    };
    if !same_delta_target {
        return Some(next);
    }
    match (last, next) {
        (
            Push::Chat {
                item:
                    ChatPush::Live {
                        event: LiveEvent::TextDelta { text: last_text },
                    },
                ..
            },
            Push::Chat {
                item:
                    ChatPush::Live {
                        event: LiveEvent::TextDelta { text: next_text },
                    },
                ..
            },
        )
        | (
            Push::Chat {
                item:
                    ChatPush::Live {
                        event: LiveEvent::ReasoningDelta { text: last_text },
                    },
                ..
            },
            Push::Chat {
                item:
                    ChatPush::Live {
                        event: LiveEvent::ReasoningDelta { text: next_text },
                    },
                ..
            },
        ) => {
            last_text.push_str(&next_text);
            None
        }
        (_, next) => Some(next),
    }
}

/// Drains pushes already queued behind `first` with `try_recv`, up to `MAX_PUSH_BATCH`,
/// merging neighbouring same-chat deltas (`merge_push`), then applies the result to
/// `app` in order so the caller draws once for the whole batch (AC4). Calls `on_reload`
/// once per `Push::Notice` whose text contains "reload", as `run_loop` did per push
/// before batching. Stops applying, without draining further, as soon as `app.exit` is
/// set.
fn apply_pushes(
    app: &mut App,
    first: Push,
    pushes: &mut mpsc::Receiver<Push>,
    mut on_reload: impl FnMut(),
) {
    let mut batch = Vec::new();
    let mut last = first;
    let mut taken = 1;
    while taken < MAX_PUSH_BATCH {
        let Ok(next) = pushes.try_recv() else {
            break;
        };
        taken += 1;
        if let Some(next) = merge_push(&mut last, next) {
            batch.push(std::mem::replace(&mut last, next));
        }
    }
    batch.push(last);

    for p in batch {
        if let Push::Notice { text, .. } = &p
            && text.to_lowercase().contains("reload")
        {
            on_reload();
        }
        app.push(p);
        if app.exit.is_some() {
            break;
        }
    }
}

/// The event loop itself, independent of the real terminal and of crossterm's own event
/// source, so it can be driven against a real daemon socket without a real terminal
/// (round 5, items A and D).
pub async fn run_loop<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    mut client: Client,
    mut app: App,
    mut input: mpsc::Receiver<InputEvent>,
    mut resize: mpsc::Receiver<(u16, u16)>,
) -> Result<Exit, TuiError> {
    let mut pushes = client.pushes();
    let client = Arc::new(client);
    let (resp_tx, mut resp_rx) = mpsc::unbounded_channel::<(u64, ClientResult)>();

    // WatchOverview and Catalog are requested once, up front: nothing else on the
    // overview (or anything that reads the catalog) can do anything until they answer.
    {
        let client = client.clone();
        let rx = client.enqueue(ClientRequest::WatchOverview);
        tokio::spawn(async move {
            let _ = Client::await_enqueued(rx).await;
        });
    }
    send_catalog_request(&client, &resp_tx);

    draw(terminal, &mut app)?;
    let exit = loop {
        if let Some(exit) = app.exit.take() {
            break exit;
        }
        submit_outbox(&mut app, &client, &resp_tx);
        for text in app.take_clipboard() {
            write_clipboard(&text);
        }

        tokio::select! {
            ev = input.recv() => {
                match ev {
                    Some(input) => app.handle_input(input),
                    None => break Exit::Disconnected,
                }
            }
            sz = resize.recv() => {
                match sz {
                    Some((cols, rows)) => app.resize(cols, rows),
                    None => break Exit::Disconnected,
                }
            }
            p = pushes.recv() => {
                match p {
                    Some(p) => {
                        // The daemon only has a way to tell the client about a reload
                        // when it fails (IF-13); re-fetch the catalog anyway, since a
                        // failed reload still keeps the old (still valid) settings.
                        apply_pushes(&mut app, p, &mut pushes, || {
                            send_catalog_request(&client, &resp_tx);
                        });
                    }
                    None => break Exit::Disconnected,
                }
            }
            r = resp_rx.recv() => {
                if let Some((tag, result)) = r {
                    if tag == BOOTSTRAP_CATALOG_TAG {
                        if let ClientResult::Ok { value: ClientResponse::Catalog { catalog } } = result {
                            app.catalog(catalog);
                        }
                    } else {
                        app.complete(tag, result);
                    }
                }
            }
            // A view-local completion elsewhere (e.g. an image decode) calling
            // `request_redraw` wakes this branch so the loop draws once more without
            // any new input, push or response, and without polling on a timer.
            _ = crate::REDRAW.notified() => {}
            // Ticks clocks and spinners and lets a notice expire; disabled whenever none
            // applies, so an idle loop still does not poll.
            _ = tokio::time::sleep(crate::TICK), if app.needs_tick() => {}
        }

        if app.exit.is_none() {
            submit_outbox(&mut app, &client, &resp_tx);
        }

        // Draw after every handled event, push and response (round 5, item D).
        draw(terminal, &mut app)?;
    };
    Ok(exit)
}

/// crossterm has no "osc52" feature (checked against the pinned version), so the clipboard
/// write is a hand-rolled OSC 52 escape sequence instead.
fn write_clipboard(text: &str) {
    use std::io::Write;
    let sequence = format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()));
    let mut stdout = io::stdout();
    let _ = stdout.write_all(sequence.as_bytes());
    let _ = stdout.flush();
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{App, TerminalGuard, TerminalIo, leave_with_best_effort, load_ui, translate_event};
    use crate::view::{
        Action, Binding, Capture, Cx, Handled, Place, Registry, RenderCx, View, ViewSpec,
    };
    use gakode_contracts::testing::{chat_summary, project_summary};
    use gakode_contracts::{
        ChatPush, ChatState, ClientRequest, ClientResponse, ClientResult, LiveEvent, LogBody,
        LogRecord, NoticeLevel, Overview, ProjectState, Push, TermFrame, TermKind, TermSummary,
    };
    use gakode_core::{ChatId, InputEvent, Key, KeyCode, TermId};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    use serde_json::Value;
    use std::cell::RefCell;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    fn unique_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gakode-tui-test-{name}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn load_ui_falls_back_to_c_spc_and_the_default_theme_without_a_config_file() {
        let dir = unique_dir("no-config");
        let paths = gakode_core::Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.clone(),
            runtime_dir: dir,
        };
        let (leader, theme) = load_ui(&paths);
        assert_eq!(leader, Key::from_str("C-SPC").unwrap());
        assert_eq!(theme.bg, crate::theme::Theme::default().bg);
        assert!(!theme.paint_background);
    }

    #[test]
    fn load_ui_reads_the_leader_and_theme_from_the_config_file() {
        let dir = unique_dir("with-config");
        let config_path = dir.join("config.json");
        let config = serde_json::json!({
            "schemaVersion": 1,
            "defaultAgent": "lead",
            "defaultProfile": "p",
            "agentsFile": "/tmp/AGENTS.md",
            "agentsFileJailed": "/tmp/AGENTS.md",
            "agentsFileUnjailed": "/tmp/AGENTS.md",
            "agentsDirs": [],
            "skillsDirs": [],
            "commandsDirs": [],
            "reviewStandardsFile": null,
            "worker": null,
            "jail": {"enable": false, "launcher": "/tmp/launcher"},
            "providers": {"x": {"kind": "copilot"}},
            "models": {},
            "profiles": {"p": {"default": {"model": "x/m", "variant": null}}},
            "approval": {"byDefault": "ask"},
            "hooks": {},
            "mcp": {},
            "projects": {},
            "notifications": {"approval": true, "question": true, "finished": true, "failed": true, "minTurnSeconds": 20},
            "keys": {"terminalLeader": "C-x"},
            "limits": {"maxParallelAgents": 1, "toolOutputBytes": 1000},
            "theme": {"background": "#010203"},
        });
        std::fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let paths = gakode_core::Paths {
            config_file: config_path,
            state_dir: dir.clone(),
            runtime_dir: dir,
        };
        let (leader, theme) = load_ui(&paths);
        assert_eq!(leader, Key::from_str("C-x").unwrap());
        assert_eq!(theme.bg, ratatui::style::Color::Rgb(0x01, 0x02, 0x03));
        assert!(theme.paint_background);
    }

    struct FakeTerminalIo {
        leave_called: Arc<AtomicBool>,
        fail_enter: bool,
    }

    impl TerminalIo for FakeTerminalIo {
        fn enter(&mut self) -> std::io::Result<()> {
            if self.fail_enter {
                return Err(std::io::Error::other("enter failed"));
            }
            Ok(())
        }
        fn leave(&mut self) -> std::io::Result<()> {
            self.leave_called.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn a_shifted_uppercase_letter_matches_the_binding_parsed_from_its_bare_letter() {
        let ev = crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('E'),
            crossterm::event::KeyModifiers::SHIFT,
        ));
        let Some(InputEvent::Key { key }) = translate_event(ev) else {
            panic!("expected a key event");
        };
        assert_eq!(key, Key::from_str("E").unwrap());
    }

    #[test]
    fn terminal_state_is_restored_even_when_a_panic_unwinds_through_the_guard() {
        let left = Arc::new(AtomicBool::new(false));
        let flag = left.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = TerminalGuard::engage(FakeTerminalIo {
                leave_called: flag,
                fail_enter: false,
            })
            .unwrap();
            panic!("simulated panic while the guard is held");
        }));
        assert!(result.is_err());
        assert!(
            left.load(Ordering::SeqCst),
            "the guard's Drop impl must run during unwind"
        );
    }

    #[test]
    fn engage_rolls_back_if_enter_fails_after_partial_setup() {
        let left = Arc::new(AtomicBool::new(false));
        let result = TerminalGuard::engage(FakeTerminalIo {
            leave_called: left.clone(),
            fail_enter: true,
        });
        assert!(result.is_err(), "enter should fail");
        assert!(
            left.load(Ordering::SeqCst),
            "failed enter should still attempt leave/rollback"
        );
    }

    #[test]
    fn leave_attempts_to_disable_raw_mode_even_if_restore_write_fails() {
        let disabled_raw = Arc::new(AtomicBool::new(false));
        let disabled_raw_flag = disabled_raw.clone();
        let err = leave_with_best_effort(
            || Err(std::io::Error::other("restore failed")),
            || {
                disabled_raw_flag.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .expect_err("restore error should surface");
        assert_eq!(err.to_string(), "restore failed");
        assert!(
            disabled_raw.load(Ordering::SeqCst),
            "raw mode restoration must still be attempted"
        );
    }

    struct InertView {
        spec: ViewSpec,
    }

    impl View for InertView {
        fn spec(&self) -> ViewSpec {
            self.spec.clone()
        }
        fn title(&self) -> String {
            "inert".to_string()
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

    #[test]
    fn app_reports_focus_at_start_and_when_the_focused_terminal_changes() {
        let term_1 = TermId::from("t-1");
        let term_2 = TermId::from("t-2");
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "term".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        let mut app = App::new(
            registry,
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({"term": term_1.as_str()}),
            },
            80,
            20,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered");

        let requests = app.take_outbox();
        let initial_tag = requests[0].0;
        assert!(matches!(
            requests.first().map(|(_, req)| req),
            Some(ClientRequest::Focus {
                chat: None,
                active: true
            })
        ));
        app.complete(
            initial_tag,
            ClientResult::Ok {
                value: ClientResponse::Done,
            },
        );
        let _ = app.take_outbox();

        app.open_action(
            super::ActionSource::Pane(app.windows.focused_id()),
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({"term": term_2.as_str()}),
            },
            crate::view::Place::Split,
        );
        app.queue_focus_request_if_changed();
        let requests = app.take_outbox();
        assert!(
            requests.iter().any(|(_, req)| matches!(
                req,
                ClientRequest::Focus {
                    chat: None,
                    active: true
                }
            )),
            "changing the focused terminal should emit a focus request"
        );
    }

    #[test]
    fn focus_changes_are_serialized_and_send_the_latest_observed_state() {
        let chat = gakode_core::ChatId::from("c-focus");
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "chat".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        let mut app = App::new(
            registry,
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({"chat": chat.as_str()}),
            },
            80,
            20,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered");

        let initial_focus = app.take_outbox();
        let initial_tag = initial_focus[0].0;

        app.handle_input(InputEvent::Focus { gained: false });
        app.handle_input(InputEvent::Focus { gained: true });
        app.handle_input(InputEvent::Focus { gained: false });
        assert!(
            app.take_outbox().is_empty(),
            "focus changes should wait for the in-flight acknowledgement"
        );

        app.complete(
            initial_tag,
            ClientResult::Ok {
                value: ClientResponse::Done,
            },
        );
        let queued = app.take_outbox();
        assert!(matches!(
            queued.first().map(|(_, req)| req),
            Some(ClientRequest::Focus {
                chat: Some(id),
                active: false
            }) if id == &chat
        ));

        let second_tag = queued[0].0;
        app.handle_input(InputEvent::Focus { gained: true });
        assert!(
            app.take_outbox().is_empty(),
            "new focus should wait for the next acknowledgement too"
        );

        app.complete(
            second_tag,
            ClientResult::Ok {
                value: ClientResponse::Done,
            },
        );
        let queued = app.take_outbox();
        assert!(matches!(
            queued.first().map(|(_, req)| req),
            Some(ClientRequest::Focus {
                chat: Some(id),
                active: true
            }) if id == &chat
        ));
    }

    #[test]
    fn app_reports_outer_focus_gain_and_loss() {
        let chat = gakode_core::ChatId::from("c-focus");
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "chat".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        let mut app = App::new(
            registry,
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({"chat": chat.as_str()}),
            },
            80,
            20,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered");

        let initial_focus = app.take_outbox();
        app.complete(
            initial_focus[0].0,
            ClientResult::Ok {
                value: ClientResponse::Done,
            },
        );
        let _ = app.take_outbox();

        app.handle_input(InputEvent::Focus { gained: false });
        let requests = app.take_outbox();
        let focus_lost_tag = requests[0].0;
        assert!(requests.iter().any(|(_, req)| {
            matches!(
                req,
                ClientRequest::Focus {
                    chat: Some(id),
                    active: false
                } if id == &chat
            )
        }));

        app.handle_input(InputEvent::Focus { gained: true });
        assert!(
            app.take_outbox().is_empty(),
            "focus gain waits for the focus-lost acknowledgement"
        );
        app.complete(
            focus_lost_tag,
            ClientResult::Ok {
                value: ClientResponse::Done,
            },
        );
        let requests = app.take_outbox();
        assert!(requests.iter().any(|(_, req)| {
            matches!(
                req,
                ClientRequest::Focus {
                    chat: Some(id),
                    active: true
                } if id == &chat
            )
        }));
    }

    struct CursorView {
        spec: ViewSpec,
        cursor: Option<(u16, u16)>,
    }

    impl View for CursorView {
        fn spec(&self) -> ViewSpec {
            self.spec.clone()
        }
        fn title(&self) -> String {
            "cursor".to_string()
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
            self.cursor
        }
    }

    fn cursor_view_spec(kind: &str) -> ViewSpec {
        ViewSpec {
            kind: kind.to_string(),
            arg: Value::Null,
        }
    }

    /// The pane's desired cursor rides in the view's `arg`, not in a closure capture:
    /// `Registry::view` takes a plain `fn` pointer, which cannot close over a local.
    fn pane_cursor_spec(cursor: Option<(u16, u16)>) -> ViewSpec {
        let arg = match cursor {
            Some((x, y)) => serde_json::json!({ "cursor": [x, y] }),
            None => Value::Null,
        };
        ViewSpec {
            kind: "cursor".to_string(),
            arg,
        }
    }

    fn cursor_from_arg(arg: &Value) -> Option<(u16, u16)> {
        let pair = arg.get("cursor")?.as_array()?;
        let x = u16::try_from(pair.first()?.as_u64()?).ok()?;
        let y = u16::try_from(pair.get(1)?.as_u64()?).ok()?;
        Some((x, y))
    }

    fn app_with_cursor_pane(cursor: Option<(u16, u16)>, cols: u16, rows: u16) -> App {
        let mut registry = Registry::new();
        registry.view("cursor", |arg| {
            Box::new(CursorView {
                spec: ViewSpec {
                    kind: "cursor".to_string(),
                    arg: arg.clone(),
                },
                cursor: cursor_from_arg(arg),
            })
        });
        App::new(
            registry,
            pane_cursor_spec(cursor),
            cols,
            rows,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("cursor view registered")
    }

    #[test]
    fn render_into_returns_the_focused_panes_cursor() {
        let mut app = app_with_cursor_pane(Some((2, 2)), 10, 5);
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        assert_eq!(app.render_into(area, &mut buf), Some((2, 2)));
    }

    #[test]
    fn render_into_ignores_a_cursor_outside_the_panes_own_rect() {
        // The status bars take rows 0 and 4; the pane's inner rect at 10x5 with a
        // border on every side is (1,2,8,1), so (0, 0) is outside it.
        let mut app = app_with_cursor_pane(Some((0, 0)), 10, 5);
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        assert_eq!(app.render_into(area, &mut buf), None);
    }

    #[test]
    fn render_into_prefers_the_topmost_floats_cursor_over_the_panes() {
        let mut app = app_with_cursor_pane(Some((2, 1)), 10, 5);
        app.push_float(Box::new(CursorView {
            spec: cursor_view_spec("float"),
            cursor: Some((3, 1)),
        }));
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        assert_eq!(app.render_into(area, &mut buf), Some((3, 1)));
    }

    #[test]
    fn render_into_gives_none_when_the_topmost_float_has_no_cursor() {
        let mut app = app_with_cursor_pane(Some((2, 1)), 10, 5);
        app.push_float(Box::new(CursorView {
            spec: cursor_view_spec("float"),
            cursor: None,
        }));
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        assert_eq!(
            app.render_into(area, &mut buf),
            None,
            "a float without its own cursor must hide it, not fall back to the pane behind it"
        );
    }

    #[test]
    fn draw_sets_the_terminal_cursor_from_render_into() {
        let mut app = app_with_cursor_pane(Some((2, 2)), 10, 5);
        let backend = ratatui::backend::TestBackend::new(10, 5);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        super::draw(&mut terminal, &mut app).unwrap();
        let position = terminal.get_cursor_position().unwrap();
        assert_eq!((position.x, position.y), (2, 2));
    }

    fn theme_with_background(r: u8, g: u8, b: u8) -> crate::theme::Theme {
        let config = gakode_core::config::ThemeConfig {
            background: Some(gakode_core::config::HexColor(r, g, b)),
            ..gakode_core::config::ThemeConfig::default()
        };
        crate::theme::Theme::from_config(&config)
    }

    #[test]
    fn background_is_not_painted_by_default() {
        let mut app = app_with_cursor_pane(None, 10, 5);
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        app.render_into(area, &mut buf);
        // the pane's inner body (row 2: row 1 is the bordered pane's top edge), left
        // untouched by the inert view itself
        assert_eq!(buf[(1, 2)].bg, super::Color::Reset);
        assert_eq!(buf[(1, 2)].fg, super::Color::Reset);
    }

    #[test]
    fn background_is_painted_in_the_pane_when_set() {
        let mut app = app_with_cursor_pane(None, 10, 5);
        let theme = theme_with_background(0x10, 0x20, 0x30);
        app.set_theme(theme);
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        app.render_into(area, &mut buf);
        assert_eq!(buf[(1, 2)].bg, theme.bg);
        assert_eq!(buf[(1, 2)].fg, theme.fg);
    }

    #[test]
    fn background_is_painted_in_a_float_when_set() {
        let mut app = app_with_cursor_pane(Some((2, 1)), 10, 5);
        app.push_float(Box::new(CursorView {
            spec: cursor_view_spec("float"),
            cursor: None,
        }));
        let theme = theme_with_background(0x10, 0x20, 0x30);
        app.set_theme(theme);
        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        app.render_into(area, &mut buf);
        // float_area = centered_rect(10x5, 60, 50) = Rect { x: 2, y: 1, width: 6, height: 2 }
        assert_eq!(buf[(3, 1)].bg, theme.bg);
        assert_eq!(buf[(3, 1)].fg, theme.fg);
    }

    fn app_with_project_pane(project_id: &str, cols: u16, rows: u16) -> App {
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "project".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        App::new(
            registry,
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({ "project": project_id }),
            },
            cols,
            rows,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered")
    }

    #[test]
    fn bars_are_drawn_on_the_first_and_last_rows() {
        let project = project_summary("PROJ", ProjectState::Ready);
        let mut app = app_with_project_pane(project.id.as_str(), 20, 6);
        let mut chat = chat_summary("c-1", ChatState::Idle);
        chat.project = project.id.clone();
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });

        let screen = app.screen(20, 6);
        assert!(screen[0].starts_with("PROJ"), "top bar missing: {screen:?}");
        assert!(
            screen[5].starts_with("PROJ"),
            "bottom bar's path missing: {screen:?}"
        );
    }

    #[test]
    fn the_bottom_bar_warning_is_red_at_the_right_edge_and_cuts_the_times_first() {
        let mut project = project_summary("PROJ", ProjectState::Ready);
        project.jailed = false;
        let mut app = app_with_project_pane(project.id.as_str(), 40, 6);
        let mut chat = chat_summary("c-1", ChatState::Idle);
        chat.project = project.id.clone();
        chat.allow_all = true;
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });

        let warning = "❄ ALLOW ALL │ UNJAILED";
        let wide = app.screen(40, 6)[5].clone();
        assert!(
            wide.contains("total 0s"),
            "the times show when there is room: {wide:?}"
        );
        assert!(
            wide.ends_with(warning),
            "the warning sits at the right edge: {wide:?}"
        );

        let narrower = app.screen(28, 6)[5].clone();
        assert!(
            !narrower.contains("total"),
            "the times are cut before the warning is: {narrower:?}"
        );
        assert!(narrower.ends_with(warning));

        assert_eq!(app.screen(11, 6)[5], "❄ ALLOW ALL");

        let area = Rect::new(0, 0, 40, 6);
        let mut buf = Buffer::empty(area);
        app.render_into(area, &mut buf);
        assert_eq!(buf[(39, 5)].fg, app.theme.red);
        assert_eq!(buf[(39, 5)].bg, app.theme.bg_alt);
        assert_eq!(buf[(0, 5)].fg, app.theme.blue);
    }

    #[test]
    fn background_painted_leaves_the_status_bars_own_colour_unchanged() {
        let project = project_summary("PROJ", ProjectState::Ready);
        let mut app = app_with_project_pane(project.id.as_str(), 20, 6);
        let mut chat = chat_summary("c-1", ChatState::Idle);
        chat.project = project.id.clone();
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });
        let theme = theme_with_background(0x10, 0x20, 0x30);
        app.set_theme(theme);
        let area = Rect::new(0, 0, 20, 6);
        let mut buf = Buffer::empty(area);
        app.render_into(area, &mut buf);
        assert_eq!(buf[(0, 0)].bg, theme.bg_alt);
        assert_eq!(buf[(0, 0)].fg, theme.fg);
    }

    #[test]
    fn four_rows_draws_no_bars_and_does_not_panic() {
        let project = project_summary("PROJ", ProjectState::Ready);
        let mut app = app_with_project_pane(project.id.as_str(), 20, 4);
        let mut chat = chat_summary("c-1", ChatState::Idle);
        chat.project = project.id.clone();
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });

        let screen = app.screen(20, 4);
        assert_eq!(screen.len(), 4);
        for line in &screen {
            assert!(!line.contains("PROJ"), "no bars under 5 rows: {screen:?}");
            assert!(!line.contains("total"), "no bars under 5 rows: {screen:?}");
        }
    }

    #[test]
    fn the_leader_menu_covers_the_bottom_bar_and_it_returns_once_closed() {
        let project = project_summary("PROJ", ProjectState::Ready);
        let mut app = app_with_project_pane(project.id.as_str(), 20, 6);
        let mut chat = chat_summary("c-1", ChatState::Idle);
        chat.project = project.id.clone();
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });
        assert!(app.screen(20, 6)[5].starts_with("PROJ"));

        app.handle_input(InputEvent::Key {
            key: Key::from_str("SPC").unwrap(),
        });
        assert!(
            !app.screen(20, 6)[5].starts_with("PROJ"),
            "the leader menu must cover the bottom bar"
        );

        app.handle_input(InputEvent::Key {
            key: Key::from_str("x").unwrap(),
        });
        assert!(
            app.screen(20, 6)[5].starts_with("PROJ"),
            "the bottom bar must return once the leader menu closes"
        );
    }

    fn app_with_a_long_frozen_bottom_bar(
        registry: Registry,
        cols: u16,
        rows: u16,
    ) -> (App, String) {
        let project = project_summary("PROJ", ProjectState::Ready);
        let project_id = project.id.clone();
        let mut app = App::new(
            registry,
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({ "project": project.id.as_str() }),
            },
            cols,
            rows,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered");
        let mut chat = chat_summary("c-1", ChatState::Idle);
        chat.project = project.id.clone();
        chat.worked_ms = 3_723_000;
        chat.turn_started = Some(1_000);
        chat.last_worked_ms = Some(124_000);
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            ..Overview::default()
        });
        // Neither `total` nor `last` depends on the clock while a turn isn't running
        // (hence "frozen"), so `now` can be anything here and still match the render.
        let spec = ViewSpec::project(&project_id);
        let bl = crate::bars::bottom_line(&spec, &app.overview, 0, cols, &app.theme);
        let right_text: String = bl.right.spans.iter().map(|s| s.content.as_ref()).collect();
        let right_width = bl.right.width();
        let path_width = Line::raw(bl.path.clone()).width();
        let filler = (cols as usize).saturating_sub(path_width + right_width);
        let expected = format!("{}{}{}", bl.path, " ".repeat(filler), right_text);
        let bar = app.screen(cols, rows)[(rows - 1) as usize].clone();
        assert_eq!(bar, expected);
        (app, bar)
    }

    fn inert_project_registry() -> Registry {
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "project".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        registry
    }

    #[test]
    fn a_notice_shorter_than_the_bar_text_clears_the_leftover_and_the_bar_returns() {
        let (mut app, bar) = app_with_a_long_frozen_bottom_bar(inert_project_registry(), 40, 6);

        app.show_notice(NoticeLevel::Info, "Saved".to_string());
        assert_eq!(
            app.screen(40, 6)[5],
            format!("{:<40}", "Saved"),
            "the notice must clear the bar's leftover symbols, not just overwrite its own text"
        );

        app.notice = None;
        assert_eq!(
            app.screen(40, 6)[5],
            bar,
            "the bottom bar must return once the notice is gone"
        );
    }

    #[test]
    fn a_leader_menu_shorter_than_the_bar_text_clears_the_leftover_and_the_bar_returns() {
        let mut registry = inert_project_registry();
        registry.bind(Binding {
            keys: "z a",
            label: "Z",
            command: "noop",
        });
        let (mut app, bar) = app_with_a_long_frozen_bottom_bar(registry, 40, 6);

        app.handle_input(InputEvent::Key {
            key: Key::from_str("SPC").unwrap(),
        });
        app.handle_input(InputEvent::Key {
            key: Key::from_str("z").unwrap(),
        });
        assert_eq!(
            app.screen(40, 6)[5],
            format!("{:<40}", "a Z  "),
            "the leader menu must clear the bar's leftover symbols even though it is shorter"
        );

        app.handle_input(InputEvent::Key {
            key: Key::from_str("x").unwrap(),
        });
        assert_eq!(
            app.screen(40, 6)[5],
            bar,
            "the bottom bar must return once the leader menu closes"
        );
    }

    #[test]
    fn a_click_on_a_bar_reaches_no_pane() {
        let app = app_with_project_pane("p-1", 20, 6);
        assert_eq!(app.pane_at(0, 0), None, "row 0 is the top bar, not a pane");
        assert_eq!(
            app.pane_at(5, 0),
            None,
            "the last row is the bottom bar, not a pane"
        );
    }

    #[test]
    fn needs_tick_is_true_for_a_running_chat_seen_from_a_terminal_pane() {
        let term_id = TermId::from("t-1");
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "term".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        let mut app = App::new(
            registry,
            ViewSpec {
                kind: "inert".to_string(),
                arg: serde_json::json!({ "term": term_id.as_str() }),
            },
            80,
            24,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered");
        assert!(!app.needs_tick(), "no overview yet, nothing to tick for");

        let project = project_summary("PROJ", ProjectState::Ready);
        let mut chat = chat_summary("c-1", ChatState::Thinking);
        chat.project = project.id.clone();
        chat.turn_started = Some(1_000);
        let term = TermSummary {
            id: term_id.clone(),
            project: Some(project.id.clone()),
            title: "shell".to_string(),
            kind: TermKind::Shell,
            exited: None,
        };
        app.overview(Overview {
            projects: vec![project],
            chats: vec![chat],
            terminals: vec![term],
            ..Overview::default()
        });

        assert!(
            app.needs_tick(),
            "a running chat in the terminal's project must keep the tick armed"
        );

        app.windows.open_split(
            super::Direction::Vertical,
            Box::new(InertView {
                spec: ViewSpec::overview(),
            }),
        );
        assert!(
            app.needs_tick(),
            "a running chat in an unfocused pane must keep the tick armed"
        );
    }

    struct TickView;

    impl View for TickView {
        fn spec(&self) -> ViewSpec {
            ViewSpec {
                kind: "chat".to_string(),
                arg: serde_json::json!({ "chat": "c-tick" }),
            }
        }
        fn title(&self) -> String {
            "tick".to_string()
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
            log("draw".to_string());
            None
        }
    }

    #[tokio::test]
    async fn run_loop_draws_again_without_input_while_a_clock_runs() {
        let _run_loop = RUN_LOOP.lock().await;
        take_log();
        let (client, server) = connect_to_silent_daemon("tick-draw").await;
        let mut registry = Registry::new();
        registry.view("chat", |_| Box::new(TickView));
        let mut app = App::new(
            registry,
            ViewSpec {
                kind: "chat".to_string(),
                arg: serde_json::json!({ "chat": "c-tick" }),
            },
            80,
            24,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("chat view registered");
        let mut chat = chat_summary("c-tick", ChatState::Thinking);
        chat.turn_started = Some(super::now_ms());
        app.overview(Overview {
            chats: vec![chat],
            ..Overview::default()
        });
        assert!(app.needs_tick(), "a running chat must keep the tick armed");

        let (input_tx, input_rx) = tokio::sync::mpsc::channel(8);
        let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
            .expect("test backend");

        let script = async move {
            let mut draws = 0usize;
            while draws < 3 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                draws += take_log().iter().filter(|e| e.as_str() == "draw").count();
            }
            drop(input_tx);
            draws
        };
        let (exit, draws) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                super::run_loop(&mut terminal, client, app, input_rx, resize_rx),
                script
            )
        })
        .await
        .expect("run_loop should draw the initial draw plus at least two ticks");
        assert_eq!(
            exit.expect("run_loop should not fail"),
            super::Exit::Disconnected
        );
        assert!(
            draws >= 3,
            "expected the initial draw plus at least two ticks, got {draws}"
        );

        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server should not hang")
            .expect("server task panicked");
    }

    struct FillView {
        spec: ViewSpec,
    }

    impl View for FillView {
        fn spec(&self) -> ViewSpec {
            self.spec.clone()
        }
        fn title(&self) -> String {
            "fill".to_string()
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
        fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
            for y in area.y..area.y + area.height {
                buf.set_string(
                    area.x,
                    y,
                    "X".repeat(area.width as usize),
                    ratatui::style::Style::default(),
                );
            }
            None
        }
    }

    struct SparseFloatView {
        spec: ViewSpec,
    }

    impl View for SparseFloatView {
        fn spec(&self) -> ViewSpec {
            self.spec.clone()
        }
        fn title(&self) -> String {
            "sparse".to_string()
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
        fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
            buf.set_string(area.x, area.y, "F", ratatui::style::Style::default());
            None
        }
    }

    #[test]
    fn a_float_clears_the_panes_text_behind_it() {
        let mut registry = Registry::new();
        registry.view("fill", |arg| {
            Box::new(FillView {
                spec: ViewSpec {
                    kind: "fill".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        let mut app = App::new(
            registry,
            cursor_view_spec("fill"),
            10,
            5,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("fill view registered");
        app.push_float(Box::new(SparseFloatView {
            spec: cursor_view_spec("sparse"),
        }));

        let area = Rect::new(0, 0, 10, 5);
        let mut buf = Buffer::empty(area);
        let _ = app.render_into(area, &mut buf);

        let float_area = super::centered_rect(area, 60, 50);
        let untouched = buf
            .cell((float_area.x + float_area.width - 1, float_area.y))
            .map(|cell| cell.symbol())
            .unwrap_or(" ");
        assert_ne!(
            untouched, "X",
            "the pane's text must not show through the float"
        );
    }

    #[test]
    fn pop_float_lets_the_next_float_of_the_same_size_get_its_area_message() {
        let mut registry = Registry::new();
        registry.view("inert", |arg| {
            Box::new(InertView {
                spec: ViewSpec {
                    kind: "inert".to_string(),
                    arg: arg.clone(),
                },
            })
        });
        let mut app = App::new(
            registry,
            cursor_view_spec("inert"),
            20,
            10,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("inert view registered");
        let _ = app.take_outbox();

        let messages_a = Arc::new(std::sync::Mutex::new(Vec::new()));
        struct RecordingView {
            spec: ViewSpec,
            messages: Arc<std::sync::Mutex<Vec<Value>>>,
        }
        impl View for RecordingView {
            fn spec(&self) -> ViewSpec {
                self.spec.clone()
            }
            fn title(&self) -> String {
                "recording".to_string()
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
                self.messages.lock().unwrap().push(value);
            }
            fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}
            fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
            fn render(
                &mut self,
                _area: Rect,
                _buf: &mut Buffer,
                _cx: &RenderCx,
            ) -> Option<(u16, u16)> {
                None
            }
        }

        app.push_float(Box::new(RecordingView {
            spec: cursor_view_spec("a"),
            messages: messages_a.clone(),
        }));
        assert!(
            messages_a
                .lock()
                .unwrap()
                .iter()
                .any(|v| v.get("area").is_some()),
            "the first float must get its area message"
        );

        app.pop_float();
        let messages_b = Arc::new(std::sync::Mutex::new(Vec::new()));
        app.push_float(Box::new(RecordingView {
            spec: cursor_view_spec("b"),
            messages: messages_b.clone(),
        }));
        assert!(
            messages_b
                .lock()
                .unwrap()
                .iter()
                .any(|v| v.get("area").is_some()),
            "a float of the same size opened after the previous one closed must still get its area message"
        );
    }

    #[derive(Default)]
    struct RunLoopOrderState {
        events: Vec<&'static str>,
    }

    struct RunLoopOrderView {
        state: Arc<Mutex<RunLoopOrderState>>,
    }

    static RUN_LOOP_ORDER_STATE: OnceLock<Arc<Mutex<RunLoopOrderState>>> = OnceLock::new();

    fn make_run_loop_order_view(_: &Value) -> Box<dyn View> {
        Box::new(RunLoopOrderView {
            state: RUN_LOOP_ORDER_STATE
                .get()
                .expect("run-loop order state initialized")
                .clone(),
        })
    }

    impl View for RunLoopOrderView {
        fn spec(&self) -> ViewSpec {
            ViewSpec {
                kind: "ordering".to_string(),
                arg: Value::Null,
            }
        }

        fn title(&self) -> String {
            "ordering".to_string()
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
            let detach = match key.code {
                gakode_core::KeyCode::Char('s') => false,
                gakode_core::KeyCode::Char('d') => true,
                _ => return Handled::No,
            };
            let event = if detach { "detach" } else { "input" };
            self.state.lock().unwrap().events.push(event);
            cx.request(ClientRequest::ChatSend {
                chat: gakode_core::ChatId::from("c-order"),
                input: vec![gakode_contracts::Part::Text {
                    text: "synthetic".into(),
                }],
            });
            if detach {
                cx.act(super::Action::Detach);
            }
            Handled::Yes
        }

        fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
            Handled::No
        }

        fn message(&mut self, _value: Value, _cx: &mut Cx) {}

        fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

        fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}

        fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
            self.state.lock().unwrap().events.push("draw");
            None
        }
    }

    #[tokio::test]
    async fn run_loop_enqueues_before_the_post_input_draw() {
        let _run_loop = RUN_LOOP.lock().await;
        assert!(
            RUN_LOOP_ORDER_STATE
                .set(Arc::new(Mutex::new(RunLoopOrderState::default())))
                .is_ok(),
            "run-loop order state should only be set once"
        );
        let state = RUN_LOOP_ORDER_STATE
            .get()
            .expect("run-loop order state initialized")
            .clone();

        check_order(&state, false).await;
        state.lock().unwrap().events.clear();
        check_order(&state, true).await;
    }

    /// `REDRAW` is process-wide, so two concurrent `run_loop`s would steal each other's wakes.
    static RUN_LOOP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A client of a daemon that never replies, so nothing it sends can drive a frame.
    async fn connect_to_silent_daemon(
        name: &str,
    ) -> (crate::client::Client, tokio::task::JoinHandle<()>) {
        let dir = unique_dir(name);
        let socket_path = dir.join("daemon.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind test socket");

        let server = tokio::spawn(async move {
            let (mut stream, _addr) = listener.accept().await.expect("accept");
            let (mut read_half, mut write_half) = stream.split();
            let _hello: Option<gakode_contracts::ClientFrame> =
                gakode_core::read_frame(&mut read_half)
                    .await
                    .expect("read hello");
            let welcome = gakode_contracts::ServerFrame::Welcome {
                protocol: gakode_contracts::PROTOCOL,
                build: "test".to_string(),
                exe: std::path::PathBuf::from("/bin/true"),
                pid: 1,
            };
            gakode_core::write_frame(&mut write_half, &welcome)
                .await
                .expect("write welcome");

            while gakode_core::read_frame::<gakode_contracts::ClientFrame, _>(&mut read_half)
                .await
                .expect("read frame")
                .is_some()
            {}
        });

        let paths = gakode_core::Paths {
            config_file: dir.join("config.json"),
            state_dir: dir.clone(),
            runtime_dir: dir,
        };
        let client = crate::client::Client::connect(&paths)
            .await
            .expect("handshake should succeed");
        (client, server)
    }

    async fn check_order(state: &Arc<Mutex<RunLoopOrderState>>, detach: bool) {
        let (mut client, server) = connect_to_silent_daemon("run-loop-order").await;
        let hook_state = state.clone();
        client.enqueue_hook = Some(Arc::new(move |req| {
            let event = match req {
                ClientRequest::Focus { .. } => "focus",
                ClientRequest::ChatSend { .. } => "enqueue",
                _ => return,
            };
            hook_state.lock().unwrap().events.push(event);
        }));

        let mut registry = Registry::new();
        registry.view("ordering", make_run_loop_order_view);
        let app = App::new(
            registry,
            ViewSpec {
                kind: "ordering".to_string(),
                arg: Value::Null,
            },
            40,
            10,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("ordering view registered");

        let (input_tx, input_rx) = tokio::sync::mpsc::channel(8);
        let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 10))
            .expect("test backend");

        input_tx
            .send(InputEvent::Key {
                key: Key::from_str("s").unwrap(),
            })
            .await
            .expect("queue send key");

        if detach {
            input_tx
                .send(InputEvent::Key {
                    key: Key::from_str("d").unwrap(),
                })
                .await
                .expect("queue detach key");
        }
        drop(input_tx);
        let exit = super::run_loop(&mut terminal, client, app, input_rx, resize_rx)
            .await
            .expect("run_loop should not fail");
        let mut expected = vec!["draw", "focus", "input", "enqueue", "draw"];
        if detach {
            assert_eq!(exit, super::Exit::Detached);
            expected.extend(["detach", "draw"]);
        } else {
            assert_eq!(exit, super::Exit::Disconnected);
        }
        assert_eq!(state.lock().unwrap().events, expected);

        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server should not hang")
            .expect("server task panicked");
    }

    thread_local! {
        /// Everything the scripted views of the current test saw, in order. Thread-local
        /// because `Registry::view` takes a plain `fn` pointer and each test drives its app
        /// on one thread.
        static SCRIPT_LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn log(event: String) {
        SCRIPT_LOG.with_borrow_mut(|events| events.push(event));
    }

    fn take_log() -> Vec<String> {
        SCRIPT_LOG.take()
    }

    fn scripted_spec(name: &str) -> ViewSpec {
        ViewSpec {
            kind: "scripted".to_string(),
            arg: Value::from(name),
        }
    }

    /// `home` opens float `a`, which stacks float `b`; `home` and `b` also prompt.
    fn scripted_actions(name: &str, key: Key) -> Vec<Action> {
        let open = |name: &str, place| Action::Open {
            spec: scripted_spec(name),
            place,
        };
        match (name, key.code) {
            ("home", KeyCode::Char('a')) => vec![open("a", Place::Float)],
            ("a", KeyCode::Char('b')) => vec![open("b", Place::Float)],
            ("b", KeyCode::Enter) => vec![Action::CloseWindow, open("split", Place::Split)],
            ("home" | "b", KeyCode::Char('p')) => vec![Action::Prompt {
                label: "path".to_string(),
                initial: String::new(),
                run: Box::new(|text| {
                    vec![Action::Message {
                        value: serde_json::json!({ "path": text }),
                    }]
                }),
            }],
            _ => Vec::new(),
        }
    }

    struct ScriptedView {
        name: String,
    }

    impl View for ScriptedView {
        fn spec(&self) -> ViewSpec {
            scripted_spec(&self.name)
        }
        fn title(&self) -> String {
            self.name.clone()
        }
        fn capture(&self) -> Capture {
            Capture::Normal
        }
        fn open(&mut self, _cx: &mut Cx) {
            log(format!("open {}", self.name));
        }
        fn close(&mut self, _cx: &mut Cx) {
            log(format!("close {}", self.name));
        }
        fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
            let InputEvent::Key { key } = ev else {
                return Handled::No;
            };
            for action in scripted_actions(&self.name, *key) {
                cx.act(action);
            }
            Handled::Yes
        }
        fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
            Handled::No
        }
        fn message(&mut self, value: Value, _cx: &mut Cx) {
            if let Some(path) = value.get("path") {
                log(format!("message {} {path}", self.name));
            }
        }
        fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}
        fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
        fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
            log(format!("draw {}", self.name));
            None
        }
    }

    /// An app showing the scripted `home` view, with its opening already logged and taken.
    fn scripted_app() -> App {
        take_log();
        let mut registry = Registry::new();
        registry.view("scripted", |arg| {
            Box::new(ScriptedView {
                name: arg.as_str().expect("scripted view name").to_string(),
            })
        });
        let app = App::new(
            registry,
            scripted_spec("home"),
            80,
            24,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("scripted view registered");
        assert_eq!(take_log(), ["open home"]);
        app
    }

    fn press(app: &mut App, keys: &[&str]) {
        for key in keys {
            app.handle_input(InputEvent::Key {
                key: Key::from_str(key).unwrap(),
            });
        }
    }

    /// `request_redraw` must wake the idle loop exactly once per call, and the loop must
    /// not draw at all while idle otherwise (no polling timer).
    #[tokio::test]
    async fn request_redraw_wakes_the_idle_loop_without_polling() {
        let _run_loop = RUN_LOOP.lock().await;
        let (client, server) = connect_to_silent_daemon("redraw-wake").await;
        let app = scripted_app();
        let (input_tx, input_rx) = tokio::sync::mpsc::channel(8);
        let (_resize_tx, resize_rx) = tokio::sync::mpsc::channel(8);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
            .expect("test backend");

        // Waits for a first draw, then long enough for any further one to show up.
        async fn settled_draws() -> Vec<String> {
            let mut draws = Vec::new();
            while draws.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
                draws = take_log();
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            draws.extend(take_log());
            draws
        }
        let script = async move {
            assert_eq!(
                settled_draws().await,
                ["draw home"],
                "only the initial draw"
            );
            for _ in 0..2 {
                crate::request_redraw();
                assert_eq!(settled_draws().await, ["draw home"], "one draw per wake");
            }
            drop(input_tx);
        };
        let (exit, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                super::run_loop(&mut terminal, client, app, input_rx, resize_rx),
                script
            )
        })
        .await
        .expect("every wake should draw and run_loop should not hang");
        assert_eq!(
            exit.expect("run_loop should not fail"),
            super::Exit::Disconnected
        );

        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server should not hang")
            .expect("server task panicked");
    }

    /// `b` emits the `[CloseWindow, Open(Split)]` pair the status float uses for RET.
    #[test]
    fn close_window_then_open_split_from_a_stacked_float_closes_only_that_float() {
        let mut app = scripted_app();
        press(&mut app, &["a", "b"]);
        assert_eq!(take_log(), ["open a", "open b"]);
        assert_eq!((app.pane_count(), app.floats.len()), (1, 2));

        press(&mut app, &["RET"]);
        assert_eq!(take_log(), ["close b", "open split"]);
        assert_eq!((app.pane_count(), app.floats.len()), (2, 1));
        assert_eq!(app.floats[0].spec(), scripted_spec("a"));
    }

    #[test]
    fn a_prompts_message_action_returns_to_the_view_that_opened_it() {
        let mut app = scripted_app();
        press(&mut app, &["p"]);
        assert_eq!(app.floats.len(), 1, "the prompt should open as a float");
        press(&mut app, &["x", "RET"]);
        assert_eq!(take_log(), ["message home \"x\""]);
        assert_eq!(app.floats.len(), 0, "the prompt should close itself on RET");

        press(&mut app, &["a", "b", "p"]);
        assert_eq!(take_log(), ["open a", "open b"]);
        assert_eq!(app.floats.len(), 3);
        press(&mut app, &["y", "RET"]);
        assert_eq!(take_log(), ["message b \"y\""]);
        assert_eq!(app.floats.len(), 2, "only the prompt should close");
    }

    thread_local! {
        /// Every `Push` the recording view of the current test saw `push()`ed to it, in
        /// order; thread-local for the same reason as `SCRIPT_LOG`.
        static RECORDED_PUSHES: RefCell<Vec<Push>> = const { RefCell::new(Vec::new()) };
    }

    fn record_push(push: Push) {
        RECORDED_PUSHES.with_borrow_mut(|pushes| pushes.push(push));
    }

    fn take_recorded_pushes() -> Vec<Push> {
        RECORDED_PUSHES.take()
    }

    struct RecordingView;

    impl View for RecordingView {
        fn spec(&self) -> ViewSpec {
            ViewSpec {
                kind: "recording".to_string(),
                arg: Value::Null,
            }
        }
        fn title(&self) -> String {
            "recording".to_string()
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
        fn push(&mut self, push: &Push, cx: &mut Cx) {
            record_push(push.clone());
            if let Push::Notice { text, .. } = push
                && text == "exit-now"
            {
                cx.act(Action::Detach);
            }
        }
        fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
        fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCx) -> Option<(u16, u16)> {
            None
        }
    }

    /// An app with one pane that only records every `push()` it sees, for `apply_pushes`
    /// tests below; it asks to detach as soon as it sees a `Push::Notice` saying
    /// "exit-now".
    fn recording_app() -> App {
        take_recorded_pushes();
        let mut registry = Registry::new();
        registry.view("recording", |_| Box::new(RecordingView));
        App::new(
            registry,
            ViewSpec {
                kind: "recording".to_string(),
                arg: Value::Null,
            },
            40,
            10,
            Key::from_str("C-SPC").unwrap(),
        )
        .expect("recording view registered")
    }

    #[test]
    fn apply_pushes_merges_adjacent_same_chat_deltas() {
        let mut app = recording_app();
        let chat = ChatId::from("c1");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Push>(8);
        tx.try_send(Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "b".into() },
            },
        })
        .unwrap();
        tx.try_send(Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "c".into() },
            },
        })
        .unwrap();
        let first = Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "a".into() },
            },
        };

        super::apply_pushes(&mut app, first, &mut rx, || {});

        assert_eq!(
            take_recorded_pushes(),
            vec![Push::Chat {
                chat: chat.clone(),
                item: ChatPush::Live {
                    event: LiveEvent::TextDelta { text: "abc".into() },
                },
            }],
            "three adjacent TextDeltas for the same chat should draw as one merged push"
        );

        tx.try_send(Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::ReasoningDelta { text: "y".into() },
            },
        })
        .unwrap();
        let first = Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::ReasoningDelta { text: "x".into() },
            },
        };

        super::apply_pushes(&mut app, first, &mut rx, || {});

        assert_eq!(
            take_recorded_pushes(),
            vec![Push::Chat {
                chat,
                item: ChatPush::Live {
                    event: LiveEvent::ReasoningDelta { text: "xy".into() },
                },
            }],
            "adjacent ReasoningDeltas for the same chat should also merge"
        );
    }

    #[test]
    fn apply_pushes_does_not_merge_across_chats_kinds_or_term_frames() {
        let mut app = recording_app();
        let c1 = ChatId::from("c1");
        let c2 = ChatId::from("c2");
        let term = TermId::from("t1");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Push>(8);
        let diff_chat = Push::Chat {
            chat: c2.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "b".into() },
            },
        };
        let diff_kind = Push::Chat {
            chat: c2,
            item: ChatPush::Live {
                event: LiveEvent::ReasoningDelta { text: "c".into() },
            },
        };
        let term_frame = |rev| Push::Term {
            term: term.clone(),
            frame: TermFrame {
                rev,
                full: true,
                cols: 1,
                rows: 1,
                changed: Vec::new(),
                cursor: None,
                mouse: false,
                title: String::new(),
                scrollback: 0,
            },
        };
        let term1 = term_frame(1);
        let term2 = term_frame(2);
        tx.try_send(diff_chat.clone()).unwrap();
        tx.try_send(diff_kind.clone()).unwrap();
        tx.try_send(term1.clone()).unwrap();
        tx.try_send(term2.clone()).unwrap();
        let first = Push::Chat {
            chat: c1,
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "a".into() },
            },
        };

        super::apply_pushes(&mut app, first.clone(), &mut rx, || {});

        assert_eq!(
            take_recorded_pushes(),
            vec![first, diff_chat, diff_kind, term1, term2],
            "different chats, different delta kinds, and every Term frame must stay separate"
        );
    }

    #[test]
    fn apply_pushes_does_not_merge_deltas_across_a_record() {
        let mut app = recording_app();
        let chat = ChatId::from("c1");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Push>(8);
        let text_b = Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "b".into() },
            },
        };
        let record = Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Record {
                record: LogRecord {
                    v: 1,
                    seq: 0,
                    at: 0,
                    body: LogBody::Notice {
                        text: "note".to_string(),
                    },
                },
            },
        };
        let text_c = Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "c".into() },
            },
        };
        tx.try_send(text_b).unwrap();
        tx.try_send(record.clone()).unwrap();
        tx.try_send(text_c.clone()).unwrap();
        let first = Push::Chat {
            chat: chat.clone(),
            item: ChatPush::Live {
                event: LiveEvent::TextDelta { text: "a".into() },
            },
        };

        super::apply_pushes(&mut app, first, &mut rx, || {});

        assert_eq!(
            take_recorded_pushes(),
            vec![
                Push::Chat {
                    chat,
                    item: ChatPush::Live {
                        event: LiveEvent::TextDelta { text: "ab".into() },
                    },
                },
                record,
                text_c,
            ],
            "a Record between two TextDeltas for the same chat must stop them merging"
        );
    }

    #[test]
    fn apply_pushes_stops_draining_at_the_batch_limit() {
        let mut app = recording_app();
        let total = super::MAX_PUSH_BATCH + 10;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Push>(total);
        for i in 1..total {
            tx.try_send(Push::Bell {
                term: TermId::from(format!("t{i}")),
            })
            .unwrap();
        }
        let first = Push::Bell {
            term: TermId::from("t0"),
        };

        super::apply_pushes(&mut app, first, &mut rx, || {});

        assert_eq!(
            take_recorded_pushes().len(),
            super::MAX_PUSH_BATCH,
            "one apply_pushes call must take at most MAX_PUSH_BATCH already-queued pushes"
        );
        assert!(
            rx.try_recv().is_ok(),
            "pushes beyond the batch limit must stay queued for the next call"
        );
    }

    #[test]
    fn apply_pushes_stops_applying_once_exit_is_set() {
        let mut app = recording_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Push>(8);
        let exit_push = Push::Notice {
            level: NoticeLevel::Info,
            text: "exit-now".to_string(),
        };
        let after = Push::Notice {
            level: NoticeLevel::Info,
            text: "after-exit".to_string(),
        };
        tx.try_send(exit_push.clone()).unwrap();
        tx.try_send(after).unwrap();
        let first = Push::Notice {
            level: NoticeLevel::Info,
            text: "before".to_string(),
        };

        super::apply_pushes(&mut app, first.clone(), &mut rx, || {});

        assert_eq!(
            take_recorded_pushes(),
            vec![first, exit_push],
            "a push applied after exit is set must not be applied too"
        );
        assert_eq!(app.exit(), Some(&super::Exit::Detached));
    }

    #[test]
    fn apply_pushes_calls_on_reload_once_per_reload_notice() {
        let mut app = recording_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Push>(8);
        tx.try_send(Push::Notice {
            level: NoticeLevel::Info,
            text: "unrelated".to_string(),
        })
        .unwrap();
        tx.try_send(Push::Notice {
            level: NoticeLevel::Warn,
            text: "Another RELOAD happened".to_string(),
        })
        .unwrap();
        let first = Push::Notice {
            level: NoticeLevel::Info,
            text: "Reloading config".to_string(),
        };

        let mut reload_count = 0;
        super::apply_pushes(&mut app, first, &mut rx, || reload_count += 1);

        assert_eq!(
            reload_count, 2,
            "on_reload must fire once per notice whose text contains \"reload\""
        );
    }
}
