//! Scrolling, cursor motion and mouse selection of the transcript, in wrapped screen rows.

use gakode_core::{MouseButton, MouseKind};

use super::*;

const WHEEL_ROWS: usize = 3;
const HEADER_ROWS: u16 = 1;

/// A wrapped row of transcript line `line`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct RowPos {
    pub(super) line: usize,
    pub(super) row: usize,
}

pub(super) struct MouseDrag {
    start: Pos,
    followed: bool,
}

impl ChatView {
    fn line_text(&self, line: usize) -> &str {
        self.tlines.get(line).map_or("", |l| &l.text)
    }

    fn row_starts(&self, line: usize) -> Vec<usize> {
        self.tlines
            .get(line)
            .map_or_else(|| vec![0], |line| line_row_starts(line, self.cols))
    }

    fn last_row_of(&self, line: usize) -> usize {
        self.row_starts(line).len() - 1
    }

    fn last_row(&self) -> RowPos {
        let line = self.tlines.len().saturating_sub(1);
        RowPos {
            line,
            row: self.last_row_of(line),
        }
    }

    pub(super) fn page(&self) -> usize {
        self.transcript_rows.max(1) as usize
    }

    pub(super) fn cursor_row(&self) -> RowPos {
        let Pos { line, col } = self.transcript.cursor();
        let row = self.row_starts(line).partition_point(|start| *start <= col) - 1;
        RowPos { line, row }.min(self.last_row())
    }

    pub(super) fn top_row(&self) -> RowPos {
        let line = self.transcript_top.min(self.last_row().line);
        RowPos {
            line,
            row: self.transcript_top_row.min(self.last_row_of(line)),
        }
    }

    pub(super) fn set_top_row(&mut self, top: RowPos) {
        self.transcript_top = top.line;
        self.transcript_top_row = top.row;
    }

    pub(super) fn max_top_row(&self) -> RowPos {
        self.step_up(self.last_row(), self.page() - 1)
    }

    pub(super) fn bottom_row(&self) -> RowPos {
        self.step_down(self.top_row(), self.page() - 1)
    }

    pub(super) fn step_up(&self, from: RowPos, mut rows: usize) -> RowPos {
        let RowPos { mut line, mut row } = from;
        while rows > row {
            if line == 0 {
                return RowPos { line: 0, row: 0 };
            }
            rows -= row + 1;
            line -= 1;
            row = self.last_row_of(line);
        }
        RowPos {
            line,
            row: row - rows,
        }
    }

    fn step_down(&self, from: RowPos, mut rows: usize) -> RowPos {
        let RowPos { mut line, mut row } = from;
        loop {
            let last = self.last_row_of(line);
            if row + rows <= last {
                return RowPos {
                    line,
                    row: row + rows,
                };
            }
            if line + 1 >= self.tlines.len() {
                return RowPos { line, row: last };
            }
            rows -= last + 1 - row;
            line += 1;
            row = 0;
        }
    }

    /// Whether new content keeps the view at the bottom.
    pub(super) fn follows_bottom(&self) -> bool {
        self.transcript.mode() == VimMode::Normal && self.cursor_row() == self.last_row()
    }

    pub(super) fn move_to_bottom(&mut self) {
        self.place_cursor(self.last_row(), 0);
    }

    pub(super) fn set_cols(&mut self, cols: u16) {
        let follow = self.follows_bottom();
        self.cols = cols;
        self.transcript.set_width(cols);
        self.prompt.buffer.set_width(cols);
        if follow {
            self.move_to_bottom();
        }
    }

    /// The grapheme at cell `x` of a row, or the row's last one. `x` is clicked/placed
    /// against the screen, where the line's own text starts after its `indent`.
    fn position_at(&self, at: RowPos, x: usize) -> Pos {
        let indent = self.tlines.get(at.line).map_or(0, |l| l.indent as usize);
        let x = x.saturating_sub(indent);
        let starts = self.row_starts(at.line);
        let start = starts[at.row];
        let end = starts.get(at.row + 1).copied().unwrap_or(usize::MAX);
        let mut col = start;
        let mut used = 0;
        for (i, symbol) in graphemes(self.line_text(at.line))
            .enumerate()
            .take(end)
            .skip(start)
        {
            col = i;
            used += wrap::cell_width(symbol);
            if used > x {
                break;
            }
        }
        Pos { line: at.line, col }
    }

    fn place_cursor(&mut self, at: RowPos, x: usize) {
        self.transcript.set_cursor(self.position_at(at, x));
    }

    /// The cursor's screen column within its row, including its line's `indent`.
    fn cursor_x(&self) -> usize {
        let Pos { line, col } = self.transcript.cursor();
        let indent = self.tlines.get(line).map_or(0, |l| l.indent as usize);
        let starts = self.row_starts(line);
        let start = starts[starts.partition_point(|start| *start <= col) - 1];
        indent
            + graphemes(self.line_text(line))
                .take(col)
                .skip(start)
                .map(wrap::cell_width)
                .sum::<usize>()
    }

    /// The keys that move by screen rows: their direction (`true` is down) and distance.
    pub(super) fn row_motion(&self, key: &Key) -> Option<(bool, usize)> {
        let page = self.page();
        if ctrl_only(&key.mods) {
            return match key.code {
                KeyCode::Char('d') => Some((true, (page / 2).max(1))),
                KeyCode::Char('u') => Some((false, (page / 2).max(1))),
                KeyCode::Char('f') => Some((true, page)),
                KeyCode::Char('b') => Some((false, page)),
                _ => None,
            };
        }
        if !no_mods(&key.mods) {
            return None;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some((true, 1)),
            KeyCode::Char('k') | KeyCode::Up => Some((false, 1)),
            KeyCode::PageDown => Some((true, page)),
            KeyCode::PageUp => Some((false, page)),
            _ => None,
        }
    }

    pub(super) fn move_rows(&mut self, down: bool, rows: usize, goal: Option<usize>) {
        let x = goal.unwrap_or_else(|| self.cursor_x());
        let cursor = self.cursor_row();
        let target = if down {
            self.step_down(cursor, rows)
        } else {
            self.step_up(cursor, rows)
        };
        self.place_cursor(target, x);
        self.transcript_goal = Some(x);
    }

    /// Whether the transcript is in the middle of a selection, search or multi-key command.
    pub(super) fn transcript_busy(&self) -> bool {
        self.transcript.mode() != VimMode::Normal || !self.transcript.pending().is_empty()
    }

    /// Scrolls the viewport and takes the cursor along only when it would leave the screen.
    /// Reaching the bottom follows new content again; scrolling up at the very top loads
    /// older history.
    pub(super) fn scroll_transcript(&mut self, down: bool, rows: usize, cx: &mut Cx) {
        let top = self.top_row();
        if down {
            let max_top = self.max_top_row();
            let top = self.step_down(top, rows).min(max_top);
            self.set_top_row(top);
            if top == max_top && self.transcript.mode() == VimMode::Normal {
                self.move_to_bottom();
            }
        } else if top == (RowPos { line: 0, row: 0 }) && self.more_before.is_some() {
            self.transcript.set_cursor(Pos::default());
            self.history_failed = false;
            self.maybe_load_more_history(cx);
        } else {
            self.set_top_row(self.step_up(top, rows));
        }
        self.keep_cursor_on_screen();
    }

    fn keep_cursor_on_screen(&mut self) {
        let cursor = self.cursor_row();
        let visible = cursor.clamp(self.top_row(), self.bottom_row());
        if visible != cursor {
            self.place_cursor(visible, self.cursor_x());
        }
    }

    fn position_under_mouse(&self, row: u16, col: u16) -> Pos {
        let row = row
            .saturating_sub(HEADER_ROWS)
            .min(self.transcript_rows.saturating_sub(1)) as usize;
        let at = self.step_down(self.top_row(), row);
        let below_text = row > 0 && at == self.step_down(self.top_row(), row - 1);
        self.position_at(at, if below_text { usize::MAX } else { col as usize })
    }

    pub(super) fn handle_mouse(
        &mut self,
        kind: MouseKind,
        button: MouseButton,
        row: u16,
        col: u16,
        cx: &mut Cx,
    ) -> Handled {
        if self.enlarged.is_some() {
            return Handled::Yes;
        }
        let above = row < HEADER_ROWS;
        let below = row >= HEADER_ROWS + self.transcript_rows;
        match (kind, button) {
            (MouseKind::ScrollUp, _) => self.scroll_transcript(false, WHEEL_ROWS, cx),
            (MouseKind::ScrollDown, _) => self.scroll_transcript(true, WHEEL_ROWS, cx),
            (MouseKind::Down, MouseButton::Left) => {
                self.mouse_drag = None;
                if !above && !below {
                    let esc = Key {
                        code: KeyCode::Esc,
                        mods: Mods::default(),
                    };
                    self.pending = None;
                    self.forward_to_buffer(esc, cx);
                    self.mouse_drag = Some(MouseDrag {
                        start: self.position_under_mouse(row, col),
                        followed: self.follows_bottom(),
                    });
                }
            }
            (MouseKind::Drag, MouseButton::Left) => {
                let Some(start) = self.mouse_drag.as_ref().map(|drag| drag.start) else {
                    return Handled::No;
                };
                if above || below {
                    self.scroll_transcript(below, 1, cx);
                }
                let end = self.position_under_mouse(row, col);
                let anchor = self.transcript.visual_anchor();
                if anchor.is_some() || end != start {
                    self.transcript
                        .select(VimMode::Visual, anchor.unwrap_or(start), end);
                }
            }
            (MouseKind::Up, _) => {
                let Some(drag) = self.mouse_drag.take() else {
                    return Handled::No;
                };
                if self.transcript.visual_anchor().is_none() {
                    return Handled::Yes;
                }
                let yank = Key {
                    code: KeyCode::Char('y'),
                    mods: Mods::default(),
                };
                self.forward_to_buffer(yank, cx);
                cx.act(Action::Notice {
                    level: NoticeLevel::Info,
                    text: "Copied selection".into(),
                });
                if drag.followed {
                    self.move_to_bottom();
                }
                self.keep_cursor_on_screen();
            }
            _ => return Handled::No,
        }
        Handled::Yes
    }
}
