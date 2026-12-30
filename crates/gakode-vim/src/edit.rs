use crate::text;
use crate::{DesiredCol, Op, Pos, Register, Snapshot, TextBuffer, VimEvent, VimMode, order};

impl TextBuffer {
    pub(crate) fn start_op(&mut self, op: Op) {
        let count = self.count.take();
        self.op = Some((op, count));
    }

    /// The product of any count typed before the pending operator and any typed
    /// before the motion, or `None` when neither was given (vim distinguishes a
    /// bare `G`/`gg` from `1G`/`1gg`).
    pub(crate) fn effective_count(&mut self) -> Option<u32> {
        let motion_count = self.count.take();
        let op_count = self.op.and_then(|(_, c)| c);
        match (motion_count, op_count) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(1) * b.unwrap_or(1)),
        }
    }

    /// Moves the cursor (or runs a pending operator) to `target`. This is the
    /// funnel for every motion except the vertical ones (`j`, `k`, `gj`,
    /// `gk`, the `C-` scroll keys), so it is also where the sticky column
    /// for those is reset back to the real column; `apply_vertical` is the
    /// counterpart that never touches it.
    pub(crate) fn apply_motion(
        &mut self,
        target: Pos,
        inclusive: bool,
        linewise: bool,
    ) -> VimEvent {
        if let Some((op, _)) = self.op.take() {
            self.pending.clear();
            let (from, to) = order(self.cursor, target);
            self.apply_operator(op, from, to, inclusive, linewise)
        } else if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            self.cursor = self.clamp_for_mode(target);
            self.desired_col = DesiredCol::Col(self.cursor.col);
            VimEvent::Moved
        } else {
            let moved = self.cursor != target;
            self.cursor = self.clamp_for_mode(target);
            self.desired_col = DesiredCol::Col(self.cursor.col);
            if moved {
                VimEvent::Moved
            } else {
                VimEvent::None
            }
        }
    }

    /// Like `apply_motion`, for the vertical motions: never resets the
    /// sticky column, so it keeps "wanting" the same column (or end of
    /// line) across lines that are too short to hold it.
    pub(crate) fn apply_vertical(&mut self, target: Pos, linewise: bool) -> VimEvent {
        if let Some((op, _)) = self.op.take() {
            self.pending.clear();
            let (from, to) = order(self.cursor, target);
            self.apply_operator(op, from, to, false, linewise)
        } else if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            self.cursor = self.clamp_for_mode(target);
            VimEvent::Moved
        } else {
            let moved = self.cursor != target;
            self.cursor = self.clamp_for_mode(target);
            if moved {
                VimEvent::Moved
            } else {
                VimEvent::None
            }
        }
    }

    pub(crate) fn apply_object(&mut self, start: Pos, end: Pos, linewise: bool) -> VimEvent {
        if let Some((op, _)) = self.op.take() {
            self.pending.clear();
            self.apply_operator(op, start, end, true, linewise)
        } else if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            self.visual_anchor = Some(start);
            self.cursor = self.clamp_for_mode(end);
            self.desired_col = DesiredCol::Col(self.cursor.col);
            VimEvent::Moved
        } else {
            VimEvent::None
        }
    }

    fn apply_operator(
        &mut self,
        op: Op,
        from: Pos,
        to: Pos,
        inclusive: bool,
        linewise: bool,
    ) -> VimEvent {
        self.push_undo();
        if linewise {
            self.op_linewise(op, from.line, to.line)
        } else {
            let to_adj = if inclusive {
                Pos {
                    line: to.line,
                    col: to.col + 1,
                }
            } else {
                to
            };
            self.op_charwise(op, from, to_adj)
        }
    }

    pub(crate) fn op_charwise(&mut self, op: Op, from: Pos, to: Pos) -> VimEvent {
        match op {
            Op::Yank => {
                let text = self.char_range_text(from, to);
                self.register = Register {
                    text: text.clone(),
                    linewise: false,
                };
                self.cursor = self.clamp_for_mode(from);
                self.sync_desired_col();
                self.undo_stack.pop();
                VimEvent::Yank { text }
            }
            Op::Delete | Op::Change => {
                let text = self.char_range_text(from, to);
                self.register = Register {
                    text: text.clone(),
                    linewise: false,
                };
                self.delete_char_range(from, to);
                if op == Op::Change {
                    self.mode = VimMode::Insert;
                }
                self.cursor = self.clamp_for_mode(from);
                self.sync_desired_col();
                VimEvent::Changed
            }
            Op::Indent | Op::Outdent => unreachable!("indent/outdent are linewise only"),
        }
    }

    pub(crate) fn op_linewise(&mut self, op: Op, from_line: usize, to_line: usize) -> VimEvent {
        match op {
            Op::Yank => {
                let text = self.lines[from_line..=to_line].join("\n") + "\n";
                self.register = Register {
                    text: text.clone(),
                    linewise: true,
                };
                let col = text::first_non_blank(&self.lines[from_line]);
                self.cursor = self.clamp_for_mode(Pos {
                    line: from_line,
                    col,
                });
                self.sync_desired_col();
                self.undo_stack.pop();
                VimEvent::Yank { text }
            }
            Op::Delete => {
                let text = self.lines[from_line..=to_line].join("\n") + "\n";
                self.register = Register {
                    text: text.clone(),
                    linewise: true,
                };
                self.remove_lines(from_line, to_line);
                let line = from_line.min(self.lines.len() - 1);
                let col = text::first_non_blank(&self.lines[line]);
                self.cursor = self.clamp_for_mode(Pos { line, col });
                self.sync_desired_col();
                VimEvent::Changed
            }
            Op::Change => {
                let text = self.lines[from_line..=to_line].join("\n") + "\n";
                self.register = Register {
                    text: text.clone(),
                    linewise: true,
                };
                self.lines
                    .splice(from_line..=to_line, std::iter::once(String::new()));
                self.mode = VimMode::Insert;
                self.cursor = Pos {
                    line: from_line,
                    col: 0,
                };
                self.sync_desired_col();
                VimEvent::Changed
            }
            Op::Indent => {
                self.indent_lines(from_line, to_line, true);
                self.cursor = self.clamp_for_mode(Pos {
                    line: from_line,
                    col: 0,
                });
                self.sync_desired_col();
                VimEvent::Changed
            }
            Op::Outdent => {
                self.indent_lines(from_line, to_line, false);
                self.cursor = self.clamp_for_mode(Pos {
                    line: from_line,
                    col: 0,
                });
                self.sync_desired_col();
                VimEvent::Changed
            }
        }
    }

    pub(crate) fn apply_doubled(&mut self, op: Op, count: u32) -> VimEvent {
        let from = self.cursor.line;
        let to = (from + count.max(1) as usize - 1).min(self.lines.len() - 1);
        self.push_undo();
        self.op_linewise(op, from, to)
    }

    pub(crate) fn delete_chars_fwd_insert(&mut self, count: u32) -> VimEvent {
        let line = self.cursor.line;
        let len = self.line_len(line);
        self.push_undo();
        if len > 0 {
            let end = (self.cursor.col + count.max(1) as usize).min(len);
            let from = self.cursor;
            let to = Pos { line, col: end };
            let text = self.char_range_text(from, to);
            self.register = Register {
                text,
                linewise: false,
            };
            self.delete_char_range(from, to);
            self.cursor = self.clamp_for_mode(from);
        }
        self.mode = VimMode::Insert;
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn undo(&mut self) -> VimEvent {
        let Some(snap) = self.undo_stack.pop() else {
            return VimEvent::None;
        };
        self.redo_stack.push(Snapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
        });
        self.lines = snap.lines;
        self.cursor = self.clamp_for_mode(snap.cursor);
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn redo(&mut self) -> VimEvent {
        let Some(snap) = self.redo_stack.pop() else {
            return VimEvent::None;
        };
        self.undo_stack.push(Snapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
        });
        self.lines = snap.lines;
        self.cursor = self.clamp_for_mode(snap.cursor);
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn delete_chars_fwd(&mut self, count: u32) -> VimEvent {
        let line = self.cursor.line;
        let len = self.line_len(line);
        if len == 0 {
            return VimEvent::None;
        }
        let end = (self.cursor.col + count.max(1) as usize).min(len);
        if end == self.cursor.col {
            return VimEvent::None;
        }
        self.push_undo();
        let from = self.cursor;
        let to = Pos { line, col: end };
        let text = self.char_range_text(from, to);
        self.register = Register {
            text,
            linewise: false,
        };
        self.delete_char_range(from, to);
        self.cursor = self.clamp_for_mode(from);
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn delete_chars_back(&mut self, count: u32) -> VimEvent {
        let start = self.cursor.col.saturating_sub(count.max(1) as usize);
        if start == self.cursor.col {
            return VimEvent::None;
        }
        self.push_undo();
        let from = Pos {
            line: self.cursor.line,
            col: start,
        };
        let to = self.cursor;
        let text = self.char_range_text(from, to);
        self.register = Register {
            text,
            linewise: false,
        };
        self.delete_char_range(from, to);
        self.cursor = self.clamp_for_mode(from);
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn delete_to_eol(&mut self, enter_insert: bool) -> VimEvent {
        let line = self.cursor.line;
        let len = self.line_len(line);
        if self.cursor.col >= len {
            if enter_insert {
                self.push_undo();
                self.mode = VimMode::Insert;
                return VimEvent::Changed;
            }
            return VimEvent::None;
        }
        self.push_undo();
        let from = self.cursor;
        let to = Pos { line, col: len };
        let text = self.char_range_text(from, to);
        self.register = Register {
            text,
            linewise: false,
        };
        self.delete_char_range(from, to);
        if enter_insert {
            self.mode = VimMode::Insert;
        }
        self.cursor = self.clamp_for_mode(from);
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn join_lines(&mut self, count: u32) -> VimEvent {
        let extra = count.max(2).saturating_sub(1) as usize;
        let last = (self.cursor.line + extra).min(self.lines.len() - 1);
        if last == self.cursor.line {
            return VimEvent::None;
        }
        self.push_undo();
        let mut joined = self.lines[self.cursor.line].trim_end().to_string();
        let mut join_col = text::len(&joined);
        for l in (self.cursor.line + 1)..=last {
            let trimmed = self.lines[l].trim_start();
            if !joined.is_empty() && !trimmed.is_empty() {
                joined.push(' ');
                join_col = text::len(&joined) - 1;
            } else {
                join_col = text::len(&joined);
            }
            joined.push_str(trimmed);
        }
        self.lines
            .splice(self.cursor.line..=last, std::iter::once(joined));
        self.cursor = self.clamp_for_mode(Pos {
            line: self.cursor.line,
            col: join_col,
        });
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn replace_char(&mut self, target: char, count: u32) -> VimEvent {
        let line = self.cursor.line;
        let len = self.line_len(line);
        let count = count.max(1) as usize;
        if self.cursor.col + count > len {
            return VimEvent::None;
        }
        self.push_undo();
        let replacement = target.to_string().repeat(count);
        let from = self.cursor;
        let to = Pos {
            line,
            col: self.cursor.col + count,
        };
        self.delete_char_range(from, to);
        self.insert_text_at(from, &replacement);
        self.cursor = self.clamp_for_mode(Pos {
            line,
            col: from.col + count - 1,
        });
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn toggle_case(&mut self, count: u32) -> VimEvent {
        let line = self.cursor.line;
        let len = self.line_len(line);
        if len == 0 {
            return VimEvent::None;
        }
        self.push_undo();
        let n = (count.max(1) as usize).min(len - self.cursor.col);
        let mut changed = false;
        let text = self.lines[line].clone();
        let graphemes: Vec<String> = {
            use unicode_segmentation::UnicodeSegmentation;
            text.graphemes(true).map(|g| g.to_string()).collect()
        };
        let mut new_graphemes = graphemes.clone();
        for g in new_graphemes.iter_mut().skip(self.cursor.col).take(n) {
            let toggled: String = g
                .chars()
                .map(|c| {
                    if c.is_uppercase() {
                        c.to_lowercase().next().unwrap_or(c)
                    } else if c.is_lowercase() {
                        c.to_uppercase().next().unwrap_or(c)
                    } else {
                        c
                    }
                })
                .collect();
            if toggled != *g {
                changed = true;
            }
            *g = toggled;
        }
        self.lines[line] = new_graphemes.concat();
        if !changed {
            self.undo_stack.pop();
        }
        self.cursor = self.clamp_for_mode(Pos {
            line,
            col: self.cursor.col + n,
        });
        self.sync_desired_col();
        VimEvent::Changed
    }

    pub(crate) fn put(&mut self, before: bool) -> VimEvent {
        if self.register.text.is_empty() {
            return VimEvent::None;
        }
        self.push_undo();
        if self.register.linewise {
            let body = self
                .register
                .text
                .strip_suffix('\n')
                .unwrap_or(&self.register.text);
            let new_lines: Vec<String> = body.split('\n').map(|s| s.to_string()).collect();
            let at = if before {
                self.cursor.line
            } else {
                self.cursor.line + 1
            };
            self.lines.splice(at..at, new_lines);
            let col = text::first_non_blank(&self.lines[at]);
            self.cursor = self.clamp_for_mode(Pos { line: at, col });
        } else {
            let line = &self.lines[self.cursor.line];
            let at_col = if before || text::len(line) == 0 {
                self.cursor.col
            } else {
                self.cursor.col + 1
            };
            let at = Pos {
                line: self.cursor.line,
                col: at_col,
            };
            let text = self.register.text.clone();
            let end = self.insert_text_at(at, &text);
            let back_one = if end.col > 0 { end.col - 1 } else { 0 };
            self.cursor = self.clamp_for_mode(Pos {
                line: end.line,
                col: back_one,
            });
        }
        self.sync_desired_col();
        VimEvent::Changed
    }
}
