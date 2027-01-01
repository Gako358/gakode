//! Modal text buffer: motions, operators, search and undo. See IF-15.

mod edit;
mod input;
mod motion;
mod text;

use std::ops::Range;

use gakode_core::{Key, KeyCode, Mods};

pub use text::graphemes;

const SHIFTWIDTH: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Editable,
    ReadOnly,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VimMode {
    Normal,
    Insert,
    Visual,
    VisualLine,
    Search,
    Command,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum VimEvent {
    None,
    Changed,
    Moved,
    ModeChanged,
    Submit,
    Yank { text: String },
    Command { text: String },
    Unhandled { key: Key },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FindKind {
    FFwd,
    FBack,
    TFwd,
    TBack,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Awaiting {
    None,
    G,
    Z,
    Find(FindKind),
    Replace,
    Object(bool),
}

/// The column that vertical motions (j, k, gj, gk, the C- scroll keys) try to
/// reach, independent of what the cursor's actual column is on the current
/// line. `End` is the sticky "always go to end of line" state `$` leaves
/// behind. Horizontal motions reset this; vertical motions never do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DesiredCol {
    Col(usize),
    End,
}

#[derive(Clone, Default)]
struct Register {
    text: String,
    linewise: bool,
}

#[derive(Clone)]
struct SearchState {
    pattern: String,
    forward: bool,
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    cursor: Pos,
}

pub struct TextBuffer {
    access: Access,
    lines: Vec<String>,
    cursor: Pos,
    mode: VimMode,
    pending: String,
    count: Option<u32>,
    op: Option<(Op, Option<u32>)>,
    awaiting: Awaiting,
    visual_anchor: Option<Pos>,
    search_forward: bool,
    last_search: Option<SearchState>,
    register: Register,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    last_find: Option<(FindKind, char)>,
    width: u16,
    replaying: bool,
    recording: Option<Vec<Key>>,
    recorded_changed: bool,
    last_change: Option<Vec<Key>>,
    /// First visible line. Not part of IF-15's public API: see `handle`'s doc
    /// comment for how a view keeps its own copy in sync using only `cursor()`
    /// and the `page` it already passes to `handle`.
    top_line: usize,
    desired_col: DesiredCol,
}

fn is_plain_char(key: &Key, c: char) -> bool {
    matches!(key.code, KeyCode::Char(ch) if ch == c)
        && !key.mods.ctrl
        && !key.mods.alt
        && !key.mods.logo
}

fn is_ctrl_char(key: &Key, c: char) -> bool {
    matches!(key.code, KeyCode::Char(ch) if ch == c)
        && key.mods.ctrl
        && !key.mods.alt
        && !key.mods.logo
}

fn plain_char(key: &Key) -> Option<char> {
    match key.code {
        KeyCode::Char(c) if !key.mods.ctrl && !key.mods.alt && !key.mods.logo => Some(c),
        _ => None,
    }
}

fn no_mods(mods: &Mods) -> bool {
    !mods.ctrl && !mods.alt && !mods.logo
}

fn order(a: Pos, b: Pos) -> (Pos, Pos) {
    if (a.line, a.col) <= (b.line, b.col) {
        (a, b)
    } else {
        (b, a)
    }
}

impl TextBuffer {
    pub fn new(access: Access) -> Self {
        Self {
            access,
            lines: vec![String::new()],
            cursor: Pos::default(),
            mode: VimMode::Normal,
            pending: String::new(),
            count: None,
            op: None,
            awaiting: Awaiting::None,
            visual_anchor: None,
            search_forward: true,
            last_search: None,
            register: Register::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_find: None,
            width: 0,
            replaying: false,
            recording: None,
            recorded_changed: false,
            last_change: None,
            top_line: 0,
            desired_col: DesiredCol::Col(0),
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.lines = split_lines(text);
        self.cursor = Pos::default();
        self.mode = VimMode::Normal;
        self.pending.clear();
        self.count = None;
        self.op = None;
        self.awaiting = Awaiting::None;
        self.visual_anchor = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_change = None;
        self.top_line = 0;
        self.desired_col = DesiredCol::Col(0);
        self.clamp_cursor();
    }

    /// Replaces the text of a buffer that is being read, keeping the mode, any half-typed
    /// command and the selection, clamped to the new text.
    pub fn refresh_text(&mut self, text: &str) {
        self.lines = split_lines(text);
        self.clamp_cursor();
        self.visual_anchor = self.visual_anchor.map(|pos| self.clamp_for_mode(pos));
        self.clamp_top_line();
    }

    /// Keeps the first `keep` lines, then appends `tail` split on `\n` (an empty result
    /// becomes one empty line), then does exactly what `refresh_text` does: clamp the
    /// cursor, the selection anchor and the top line. Mode, pending keys, undo and the
    /// wanted column stay as they are. The caller is responsible for `keep` matching the
    /// lines already in the buffer; unlike `replace_lines`, this never resets the wanted
    /// column and does clamp the selection.
    pub fn refresh_tail(&mut self, keep: usize, tail: Option<&str>) {
        self.lines.truncate(keep.min(self.lines.len()));
        if let Some(tail) = tail {
            self.lines.extend(split_lines(tail));
        }
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.clamp_cursor();
        self.visual_anchor = self.visual_anchor.map(|pos| self.clamp_for_mode(pos));
        self.clamp_top_line();
    }

    pub fn append_lines(&mut self, lines: &[String]) {
        let was_at_end = self.cursor.line + 1 >= self.lines.len();
        if self.lines.len() == 1 && self.lines[0].is_empty() {
            self.lines.clear();
        }
        self.lines.extend(lines.iter().cloned());
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        if was_at_end {
            self.cursor.line = self.lines.len() - 1;
            self.clamp_cursor();
        } else {
            self.clamp_cursor();
        }
        self.clamp_top_line();
        self.desired_col = DesiredCol::Col(self.cursor.col);
    }

    pub fn replace_lines(&mut self, range: Range<usize>, lines: &[String]) {
        let end = range.end.min(self.lines.len());
        let start = range.start.min(end);
        self.lines.splice(start..end, lines.iter().cloned());
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.clamp_cursor();
        self.clamp_top_line();
        self.desired_col = DesiredCol::Col(self.cursor.col);
    }

    pub fn insert(&mut self, text: &str) {
        if !self.editable() {
            return;
        }
        self.push_undo();
        let end = self.insert_text_at(self.cursor, text);
        self.cursor = self.clamp_for_mode(end);
        self.desired_col = DesiredCol::Col(self.cursor.col);
    }

    /// Replaces the `count` graphemes before the cursor on its line (clamped to the start of
    /// the line) with `text`, for accepting a completion. Insert mode only; like other
    /// insert-mode edits, this pushes no undo snapshot of its own, so it undoes together with
    /// the typing before it.
    pub fn replace_before_cursor(&mut self, count: usize, text: &str) {
        if !matches!(self.mode, VimMode::Insert) {
            return;
        }
        let from = Pos {
            line: self.cursor.line,
            col: self.cursor.col.saturating_sub(count),
        };
        self.delete_char_range(from, self.cursor);
        let end = self.insert_text_at(from, text);
        self.cursor = self.clamp_for_mode(end);
        self.sync_desired_col();
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn cursor(&self) -> Pos {
        self.cursor
    }

    pub fn set_cursor(&mut self, pos: Pos) {
        self.cursor = self.clamp_for_mode(pos);
        self.desired_col = DesiredCol::Col(self.cursor.col);
    }

    pub fn visual_anchor(&self) -> Option<Pos> {
        self.visual_anchor
    }

    /// Selects from `anchor` to `cursor`; `mode` is `Visual` or `VisualLine`.
    pub fn select(&mut self, mode: VimMode, anchor: Pos, cursor: Pos) {
        self.mode = mode;
        self.visual_anchor = Some(self.clamp_for_mode(anchor));
        self.set_cursor(cursor);
    }

    /// For a view that scrolls by itself, so `H`, `M` and `L` match what it shows.
    pub fn set_top_line(&mut self, line: usize) {
        self.top_line = line;
        self.clamp_top_line();
    }

    pub fn mode(&self) -> VimMode {
        self.mode
    }

    pub fn pending(&self) -> &str {
        &self.pending
    }

    pub fn selection(&self) -> Option<(Pos, Pos)> {
        let anchor = self.visual_anchor?;
        let (a, b) = order(anchor, self.cursor);
        match self.mode {
            VimMode::VisualLine => Some((
                Pos {
                    line: a.line,
                    col: 0,
                },
                Pos {
                    line: b.line,
                    col: text::last_col(&self.lines[b.line]),
                },
            )),
            VimMode::Visual => Some((a, b)),
            _ => None,
        }
    }

    pub fn search_matches(&self, line: usize) -> Vec<Range<usize>> {
        let Some(search) = &self.last_search else {
            return Vec::new();
        };
        if search.pattern.is_empty() || line >= self.lines.len() {
            return Vec::new();
        }
        find_matches(&self.lines[line], &search.pattern)
    }

    pub fn set_width(&mut self, cells: u16) {
        self.width = cells;
    }

    /// `page` is the view's visible row count; `handle` keeps a private top
    /// line in sync with it for `H`, `M`, `L`, `zz` and the `C-` scroll keys.
    /// That line is not public API (IF-15 has no scroll accessor), so a view
    /// that wants to mirror it keeps its own `top_line`, starting at 0, and
    /// after every `handle` call applies the same rule from `cursor()` and
    /// the same `page`: if `cursor().line < top_line`, set `top_line =
    /// cursor().line`; else if `cursor().line >= top_line + page.max(1)`,
    /// set `top_line = cursor().line + 1 - page.max(1)`. Using the same
    /// `page` on both sides keeps the view's copy identical to the buffer's.
    pub fn handle(&mut self, key: Key, page: u16) -> VimEvent {
        let idle = self.is_idle();
        let is_dot = is_plain_char(&key, '.');
        let is_bare_undo = is_plain_char(&key, 'u');
        let is_redo = is_ctrl_char(&key, 'r');
        if !self.replaying && idle && !is_dot && !is_bare_undo && !is_redo {
            self.recording = Some(vec![key]);
            self.recorded_changed = false;
        } else if !self.replaying
            && let Some(rec) = &mut self.recording
        {
            rec.push(key);
        }

        let event = self.dispatch(key, page);
        self.follow_cursor(page);

        if !self.replaying {
            if matches!(event, VimEvent::Changed) {
                self.recorded_changed = true;
            }
            if self.is_idle() {
                if self.recorded_changed {
                    self.last_change = self.recording.take();
                } else {
                    self.recording = None;
                }
                self.recorded_changed = false;
            }
        }

        event
    }

    fn is_idle(&self) -> bool {
        matches!(self.mode, VimMode::Normal)
            && self.pending.is_empty()
            && self.op.is_none()
            && matches!(self.awaiting, Awaiting::None)
    }

    fn editable(&self) -> bool {
        matches!(self.access, Access::Editable)
    }

    fn dispatch(&mut self, key: Key, page: u16) -> VimEvent {
        match self.mode {
            VimMode::Insert => self.handle_insert(key),
            VimMode::Search => self.handle_search(key),
            VimMode::Command => self.handle_command(key),
            VimMode::Normal | VimMode::Visual | VimMode::VisualLine => {
                self.handle_normal(key, page)
            }
        }
    }

    fn clamp_cursor(&mut self) {
        self.cursor = self.clamp_for_mode(self.cursor);
    }

    fn clamp_top_line(&mut self) {
        self.top_line = self.top_line.min(self.lines.len().saturating_sub(1));
    }

    /// Scrolls the private top line by the least amount needed to keep the
    /// cursor inside `[top_line, top_line + page)`, the same rule a view
    /// following `cursor()` and `page` on its own would apply.
    fn follow_cursor(&mut self, page: u16) {
        let height = (page as usize).max(1);
        if self.cursor.line < self.top_line {
            self.top_line = self.cursor.line;
        } else if self.cursor.line >= self.top_line + height {
            self.top_line = self.cursor.line + 1 - height;
        }
        self.clamp_top_line();
    }

    /// Rows currently visible, given the view's `page` and the private top
    /// line, clamped so it never runs past the end of the buffer.
    fn visible_height(&self, page: u16) -> usize {
        let page = (page as usize).max(1);
        page.min(self.lines.len().saturating_sub(self.top_line))
            .max(1)
    }

    fn resolve_desired(&self, line: usize, desired: DesiredCol) -> usize {
        let max = text::last_col(&self.lines[line]);
        match desired {
            DesiredCol::Col(c) => c.min(max),
            DesiredCol::End => max,
        }
    }

    fn resolve_desired_col(&self, line: usize) -> usize {
        self.resolve_desired(line, self.desired_col)
    }

    fn sync_desired_col(&mut self) {
        self.desired_col = DesiredCol::Col(self.cursor.col);
    }

    fn clamp_for_mode(&self, pos: Pos) -> Pos {
        let line = pos.line.min(self.lines.len().saturating_sub(1));
        let max_col = if matches!(self.mode, VimMode::Insert) {
            text::len(&self.lines[line])
        } else {
            text::last_col(&self.lines[line])
        };
        Pos {
            line,
            col: pos.col.min(max_col),
        }
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(Snapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
        });
        self.redo_stack.clear();
    }

    fn insert_text_at(&mut self, pos: Pos, text: &str) -> Pos {
        if text.is_empty() {
            return pos;
        }
        let line = self.lines[pos.line].clone();
        let byte = text::byte_at(&line, pos.col);
        let head = &line[..byte];
        let tail = &line[byte..];
        let parts: Vec<&str> = text.split('\n').collect();
        if parts.len() == 1 {
            let merged = format!("{head}{}{tail}", parts[0]);
            let end_col = pos.col + text::len(parts[0]);
            self.lines[pos.line] = merged;
            Pos {
                line: pos.line,
                col: end_col,
            }
        } else {
            let last_idx = parts.len() - 1;
            let first = format!("{head}{}", parts[0]);
            let last = format!("{}{tail}", parts[last_idx]);
            let mut new_lines = vec![first];
            new_lines.extend(parts[1..last_idx].iter().map(|p| p.to_string()));
            new_lines.push(last);
            let end_line = pos.line + last_idx;
            let end_col = text::len(parts[last_idx]);
            self.lines.splice(pos.line..=pos.line, new_lines);
            Pos {
                line: end_line,
                col: end_col,
            }
        }
    }

    fn char_range_text(&self, from: Pos, to: Pos) -> String {
        if from.line == to.line {
            let line = &self.lines[from.line];
            let a = text::byte_at(line, from.col);
            let b = text::byte_at(line, to.col);
            line[a..b].to_string()
        } else {
            let mut s = String::new();
            let first = &self.lines[from.line];
            s.push_str(&first[text::byte_at(first, from.col)..]);
            s.push('\n');
            for l in &self.lines[from.line + 1..to.line] {
                s.push_str(l);
                s.push('\n');
            }
            let last = &self.lines[to.line];
            s.push_str(&last[..text::byte_at(last, to.col)]);
            s
        }
    }

    fn delete_char_range(&mut self, from: Pos, to: Pos) {
        if from.line == to.line {
            let line = &mut self.lines[from.line];
            let a = text::byte_at(line, from.col);
            let b = text::byte_at(line, to.col);
            line.replace_range(a..b, "");
        } else {
            let first_line = &self.lines[from.line];
            let a = text::byte_at(first_line, from.col);
            let head = first_line[..a].to_string();
            let last_line = &self.lines[to.line];
            let b = text::byte_at(last_line, to.col);
            let tail = last_line[b..].to_string();
            self.lines
                .splice(from.line..=to.line, std::iter::once(head + &tail));
        }
    }

    fn remove_lines(&mut self, from: usize, to: usize) {
        self.lines.splice(from..=to, std::iter::empty::<String>());
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
    }

    fn indent_lines(&mut self, from: usize, to: usize, indent: bool) {
        for line in &mut self.lines[from..=to] {
            if indent {
                line.insert_str(0, &" ".repeat(SHIFTWIDTH));
            } else {
                let remove = line
                    .chars()
                    .take(SHIFTWIDTH)
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .count();
                *line = line.chars().skip(remove).collect();
            }
        }
    }
}

fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn find_matches(line: &str, pattern: &str) -> Vec<Range<usize>> {
    if pattern.is_empty() {
        return Vec::new();
    }
    let graphemes: Vec<&str> = {
        use unicode_segmentation::UnicodeSegmentation;
        line.graphemes(true).collect()
    };
    let pat: Vec<&str> = {
        use unicode_segmentation::UnicodeSegmentation;
        pattern.graphemes(true).collect()
    };
    let mut out = Vec::new();
    if pat.is_empty() || pat.len() > graphemes.len() {
        return out;
    }
    for start in 0..=(graphemes.len() - pat.len()) {
        if graphemes[start..start + pat.len()] == pat[..] {
            out.push(start..start + pat.len());
        }
    }
    out
}
