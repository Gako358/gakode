use std::collections::BTreeMap;

use gakode_contracts::{ClientRequest, ClientResult, Color, Overview, Push, Row, Style, TermFrame};
use gakode_core::{InputEvent, Key, KeyCode, Mods, MouseKind, ProjectId, TermId, sanitize};
use gakode_tui::{Action, Capture, Cx, Handled, Place, RenderCx, Then, View, ViewSpec};
use gakode_vim::{Access, Pos, TextBuffer, VimEvent, VimMode};
use ratatui::{buffer::Buffer, layout::Rect};
use serde_json::Value;

/// Lines of scrollback fetched per `TermScrollback` page (IF-14's `from`/`count`).
const SCROLLBACK_PAGE: u16 = 200;

struct ScrollState {
    buffer: TextBuffer,
    loaded_pages: u32,
    has_more: bool,
    pending_tag: Option<u64>,
}

pub struct TermView {
    id: TermId,
    /// Opened via `ViewSpec::popup`: a large float that closes itself on a clean exit
    /// and, once closed, always closes the underlying terminal rather than unwatching.
    popup: bool,
    cols: u16,
    rows: u16,
    area_cols: u16,
    area_rows: u16,
    sent_size: Option<(u16, u16)>,
    watch_tag: Option<u64>,
    grid: BTreeMap<u32, Row>,
    cursor_row: Option<u16>,
    cursor_col: Option<u16>,
    title: String,
    mouse: bool,
    exited: Option<i32>,
    lost: bool,
    scroll: Option<ScrollState>,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let id = arg
        .get("term")
        .and_then(Value::as_str)
        .map(TermId::from)
        .unwrap_or_default();
    let popup = arg.get("popup").and_then(Value::as_bool).unwrap_or(false);
    let title = id.as_str().to_string();
    Box::new(TermView {
        id,
        popup,
        cols: 80,
        rows: 24,
        area_cols: 80,
        area_rows: 24,
        sent_size: None,
        watch_tag: None,
        grid: BTreeMap::new(),
        cursor_row: None,
        cursor_col: None,
        title,
        mouse: false,
        exited: None,
        lost: false,
        scroll: None,
    })
}

impl TermView {
    fn apply(&mut self, frame: &TermFrame) {
        if frame.full {
            self.grid.clear();
        }
        self.cols = frame.cols;
        self.rows = frame.rows;
        for row in &frame.changed {
            self.grid.insert(row.y, row.clone());
        }
        self.cursor_row = frame.cursor.as_ref().map(|c| c.row);
        self.cursor_col = frame.cursor.as_ref().map(|c| c.col);
        self.title = sanitize(&frame.title).into_owned();
        self.mouse = frame.mouse;
    }

    fn sibling(
        &self,
        overview: &Overview,
        project: Option<&ProjectId>,
        forward: bool,
    ) -> Option<TermId> {
        let ids: Vec<&TermId> = overview
            .terminals
            .iter()
            .filter(|t| project.is_none() || t.project.as_ref() == project)
            .map(|t| &t.id)
            .collect();
        if ids.is_empty() {
            return None;
        }
        let pos = ids.iter().position(|id| *id == &self.id)?;
        let next = if forward {
            (pos + 1) % ids.len()
        } else {
            (pos + ids.len() - 1) % ids.len()
        };
        Some(ids[next].clone())
    }

    /// Applies the pane's current area, sent once after `open` and again on every resize
    /// (IF-16's new `message` convention; see `message`).
    fn apply_area(&mut self, cols: u16, rows: u16, cx: &mut Cx) {
        self.area_cols = cols;
        self.area_rows = rows;
        if self.lost {
            return;
        }
        if self.watch_tag.is_none() && self.sent_size.is_none() {
            self.watch_tag = Some(cx.request(ClientRequest::TermWatch {
                term: self.id.clone(),
                cols,
                rows,
            }));
            self.sent_size = Some((cols, rows));
        } else if self.sent_size != Some((cols, rows)) {
            cx.request(ClientRequest::TermResize {
                term: self.id.clone(),
                cols,
                rows,
            });
            self.sent_size = Some((cols, rows));
        }
    }

    fn screen_lines(&self) -> Vec<String> {
        (0..self.rows)
            .map(|y| {
                self.grid
                    .get(&u32::from(y))
                    .map(|row| row.runs.iter().map(|r| r.text.as_str()).collect::<String>())
                    .unwrap_or_default()
            })
            .collect()
    }

    fn enter_scroll(&mut self, cx: &mut Cx) {
        let mut buffer = TextBuffer::new(Access::ReadOnly);
        let lines = self.screen_lines();
        buffer.set_text(&lines.join("\n"));
        buffer.set_cursor(Pos {
            line: lines.len().saturating_sub(1),
            col: 0,
        });
        let mut state = ScrollState {
            buffer,
            loaded_pages: 0,
            has_more: true,
            pending_tag: None,
        };
        self.request_more_scrollback(&mut state, cx);
        self.scroll = Some(state);
    }

    fn request_more_scrollback(&self, state: &mut ScrollState, cx: &mut Cx) {
        if !state.has_more || state.pending_tag.is_some() {
            return;
        }
        let from = state.loaded_pages * u32::from(SCROLLBACK_PAGE);
        let tag = cx.request(ClientRequest::TermScrollback {
            term: self.id.clone(),
            from,
            count: SCROLLBACK_PAGE,
        });
        state.pending_tag = Some(tag);
    }

    fn exit_scroll_key(mode: VimMode, key: &Key) -> bool {
        mode == VimMode::Normal
            && key.mods == Mods::default()
            && matches!(
                key.code,
                KeyCode::Char('q') | KeyCode::Char('i') | KeyCode::Esc
            )
    }
}

impl View for TermView {
    fn spec(&self) -> ViewSpec {
        ViewSpec::term(&self.id)
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn capture(&self) -> Capture {
        Capture::Raw
    }

    fn open(&mut self, _cx: &mut Cx) {}

    fn close(&mut self, cx: &mut Cx) {
        if self.watch_tag.is_some() {
            cx.request(ClientRequest::TermUnwatch {
                term: self.id.clone(),
            });
        }
        // A popup is a one-off foreground session (e.g. lazygit): dismissing it ends the
        // terminal too, not just this view's watch of it.
        if self.popup {
            cx.request(ClientRequest::TermClose {
                term: self.id.clone(),
            });
        }
    }

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        if self.exited.is_some() || self.lost {
            if let InputEvent::Key { key } = ev
                && matches!(key.code, KeyCode::Enter)
            {
                // A popup's `close()` sends `TermClose` itself; sending it here too would
                // send it twice.
                if self.exited.is_some() && !self.popup {
                    cx.request(ClientRequest::TermClose {
                        term: self.id.clone(),
                    });
                }
                cx.act(Action::CloseWindow);
            }
            return Handled::Yes;
        }

        if let Some(mut state) = self.scroll.take() {
            if let InputEvent::Key { key } = ev {
                if Self::exit_scroll_key(state.buffer.mode(), key) {
                    self.scroll = None;
                    return Handled::Yes;
                }
                let page = self.area_rows.max(1);
                state.buffer.set_width(self.area_cols);
                let event = state.buffer.handle(*key, page);
                if let VimEvent::Yank { text } = event {
                    cx.act(Action::Clipboard { text });
                }
                if state.buffer.cursor().line == 0 {
                    self.request_more_scrollback(&mut state, cx);
                }
                self.scroll = Some(state);
                return Handled::Yes;
            }
            if let InputEvent::Mouse {
                kind: MouseKind::ScrollUp,
                ..
            } = ev
            {
                let cursor = state.buffer.cursor();
                state.buffer.set_cursor(Pos {
                    line: cursor.line.saturating_sub(3),
                    col: cursor.col,
                });
                if state.buffer.cursor().line == 0 {
                    self.request_more_scrollback(&mut state, cx);
                }
            }
            if let InputEvent::Mouse {
                kind: MouseKind::ScrollDown,
                ..
            } = ev
            {
                let cursor = state.buffer.cursor();
                state.buffer.set_cursor(Pos {
                    line: cursor.line + 3,
                    col: cursor.col,
                });
            }
            self.scroll = Some(state);
            return Handled::Yes;
        }

        if let InputEvent::Mouse {
            kind: MouseKind::ScrollUp | MouseKind::ScrollDown,
            ..
        } = ev
            && !self.mouse
        {
            self.enter_scroll(cx);
            return Handled::Yes;
        }

        cx.request(ClientRequest::TermInput {
            term: self.id.clone(),
            event: ev.clone(),
        });
        Handled::Yes
    }

    fn command(&mut self, id: &str, cx: &mut Cx) -> Handled {
        match id {
            "term.scroll" => {
                if self.scroll.is_none() {
                    self.enter_scroll(cx);
                } else {
                    self.scroll = None;
                }
                Handled::Yes
            }
            "term.toggle" => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            "term.next" | "term.prev" => {
                let forward = id == "term.next";
                if let Some(next) = self.sibling(cx.overview(), cx.project(), forward) {
                    cx.act(Action::Open {
                        spec: ViewSpec::term(&next),
                        place: Place::Current,
                    });
                }
                Handled::Yes
            }
            "term.rename" => {
                let term = self.id.clone();
                let initial = self.title.clone();
                cx.act(Action::Prompt {
                    label: "Rename terminal".into(),
                    initial,
                    run: Box::new(move |text| {
                        vec![Action::Request {
                            req: ClientRequest::TermRename {
                                term: term.clone(),
                                title: text,
                            },
                            then: Then::Nothing,
                        }]
                    }),
                });
                Handled::Yes
            }
            "term.send-interrupt" => {
                cx.request(ClientRequest::TermInput {
                    term: self.id.clone(),
                    event: InputEvent::Key {
                        key: Key {
                            code: KeyCode::Char('c'),
                            mods: Mods {
                                ctrl: true,
                                ..Mods::default()
                            },
                        },
                    },
                });
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn message(&mut self, value: Value, cx: &mut Cx) {
        if let Some(area) = value.get("area") {
            let cols = area
                .get("cols")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(self.area_cols)) as u16;
            let rows = area
                .get("rows")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(self.area_rows)) as u16;
            if cols > 0 && rows > 0 {
                self.apply_area(cols, rows, cx);
            }
        }
    }

    fn push(&mut self, push: &Push, cx: &mut Cx) {
        match push {
            Push::Term { term, frame } if term == &self.id => self.apply(frame),
            Push::TermExited { term, code } if term == &self.id => {
                self.exited = Some(code.unwrap_or(0));
                if self.popup && *code == Some(0) {
                    cx.act(Action::CloseWindow);
                }
            }
            Push::Overview { overview } => {
                if let Some(t) = overview.terminals.iter().find(|t| t.id == self.id) {
                    self.exited = t.exited;
                    if self.popup && t.exited == Some(0) {
                        cx.act(Action::CloseWindow);
                    }
                } else if !self.lost && self.sent_size.is_some() && self.watch_tag.is_none() {
                    // The terminal disappeared from the overview entirely, after a watch
                    // already succeeded (closed elsewhere or lost across a daemon restart);
                    // treat it the same as a failed watch.
                    self.lost = true;
                }
            }
            _ => {}
        }
    }

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        if self.watch_tag == Some(tag) {
            if matches!(result, ClientResult::Err { .. }) {
                self.lost = true;
            }
            self.watch_tag = None;
            return;
        }
        if let Some(state) = &mut self.scroll
            && state.pending_tag == Some(tag)
        {
            state.pending_tag = None;
            match result {
                ClientResult::Ok {
                    value: gakode_contracts::ClientResponse::Rows { rows },
                } => {
                    let lines: Vec<String> = rows
                        .iter()
                        .map(|row| row.runs.iter().map(|r| r.text.as_str()).collect())
                        .collect();
                    state.has_more = lines.len() >= usize::from(SCROLLBACK_PAGE);
                    state.loaded_pages += 1;
                    if !lines.is_empty() {
                        let cursor = state.buffer.cursor();
                        let inserted = lines.len();
                        state.buffer.replace_lines(0..0, &lines);
                        state.buffer.set_cursor(Pos {
                            line: cursor.line + inserted,
                            col: cursor.col,
                        });
                    }
                }
                _ => state.has_more = false,
            }
            return;
        }
        let _ = cx;
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        if let Some(code) = self.exited {
            let text = format!("process exited ({code}) - press RET to close");
            let color = if code == 0 {
                cx.theme.green
            } else {
                cx.theme.red
            };
            buf.set_stringn(
                area.x,
                area.y,
                &text,
                usize::from(area.width),
                ratatui::style::Style::default().fg(color),
            );
            return None;
        }
        if self.lost {
            let text = "terminal is gone - press RET to close";
            buf.set_stringn(
                area.x,
                area.y,
                text,
                usize::from(area.width),
                ratatui::style::Style::default().fg(cx.theme.red),
            );
            return None;
        }
        if let Some(state) = &mut self.scroll {
            state.buffer.set_width(area.width);
            let lines = state.buffer.lines();
            for (y, line) in lines.iter().enumerate().take(usize::from(area.height)) {
                buf.set_stringn(
                    area.x,
                    area.y + y as u16,
                    line,
                    usize::from(area.width),
                    ratatui::style::Style::default()
                        .fg(cx.theme.fg)
                        .bg(cx.theme.bg_alt),
                );
            }
            let cursor = state.buffer.cursor();
            let status = "-- SCROLL -- q/i/ESC to return";
            if area.height > 0 {
                buf.set_stringn(
                    area.x,
                    area.y + area.height - 1,
                    status,
                    usize::from(area.width),
                    ratatui::style::Style::default()
                        .fg(cx.theme.yellow)
                        .bg(cx.theme.bg_alt),
                );
            }
            return cx.focused.then(|| {
                (
                    area.x + cursor.col as u16,
                    area.y + cursor.line.min(usize::from(area.height.saturating_sub(1))) as u16,
                )
            });
        }
        for y in 0..area.height.min(self.rows) {
            if let Some(row) = self.grid.get(&u32::from(y)) {
                let mut x = 0u16;
                for run in &row.runs {
                    if x >= area.width {
                        break;
                    }
                    let max_width = usize::from(area.width - x);
                    buf.set_stringn(
                        area.x + x,
                        area.y + y,
                        &run.text,
                        max_width,
                        to_style(&run.style),
                    );
                    x = x.saturating_add(run.cells);
                }
            }
        }
        if cx.focused
            && let (Some(row), Some(col)) = (self.cursor_row, self.cursor_col)
            && row < area.height
            && col < area.width
        {
            return Some((area.x + col, area.y + row));
        }
        None
    }

    fn float_size(&self) -> (u16, u16) {
        if self.popup { (95, 90) } else { (60, 50) }
    }
}

fn to_style(style: &Style) -> ratatui::style::Style {
    use ratatui::style::Modifier;
    let mut s = ratatui::style::Style::default();
    if let Some(fg) = &style.fg {
        s = s.fg(to_color(fg));
    }
    if let Some(bg) = &style.bg {
        s = s.bg(to_color(bg));
    }
    let mut m = Modifier::empty();
    if style.attrs & 1 != 0 {
        m |= Modifier::BOLD;
    }
    if style.attrs & 2 != 0 {
        m |= Modifier::DIM;
    }
    if style.attrs & 4 != 0 {
        m |= Modifier::ITALIC;
    }
    if style.attrs & 8 != 0 {
        m |= Modifier::UNDERLINED;
    }
    if style.attrs & 16 != 0 {
        m |= Modifier::REVERSED;
    }
    if style.attrs & 32 != 0 {
        m |= Modifier::CROSSED_OUT;
    }
    if style.attrs & 64 != 0 {
        m |= Modifier::HIDDEN;
    }
    s.add_modifier(m)
}

fn to_color(c: &Color) -> ratatui::style::Color {
    match c {
        Color::Index(i) => ratatui::style::Color::Indexed(*i),
        Color::Rgb(r, g, b) => ratatui::style::Color::Rgb(*r, *g, *b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(code: KeyCode) -> Key {
        Key {
            code,
            mods: Mods::default(),
        }
    }

    #[test]
    fn q_i_and_esc_exit_scroll_only_from_normal_mode() {
        for code in [KeyCode::Char('q'), KeyCode::Char('i'), KeyCode::Esc] {
            assert!(TermView::exit_scroll_key(VimMode::Normal, &plain(code)));
            assert!(!TermView::exit_scroll_key(VimMode::Visual, &plain(code)));
            assert!(!TermView::exit_scroll_key(VimMode::Insert, &plain(code)));
        }
    }

    #[test]
    fn other_keys_never_exit_scroll_mode() {
        assert!(!TermView::exit_scroll_key(
            VimMode::Normal,
            &plain(KeyCode::Char('j'))
        ));
        assert!(!TermView::exit_scroll_key(
            VimMode::Normal,
            &plain(KeyCode::Char('y'))
        ));
    }

    #[test]
    fn a_ctrl_modified_q_does_not_exit_scroll_mode() {
        let key = Key {
            code: KeyCode::Char('q'),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        };
        assert!(!TermView::exit_scroll_key(VimMode::Normal, &key));
    }
}
