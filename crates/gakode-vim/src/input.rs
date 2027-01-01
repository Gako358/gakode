use gakode_core::{Key, KeyCode, Mods};

use crate::text;
use crate::{
    Awaiting, DesiredCol, FindKind, Op, Pos, TextBuffer, VimEvent, VimMode, is_ctrl_char,
    is_plain_char, no_mods, plain_char,
};

fn op_char(op: Op) -> char {
    match op {
        Op::Delete => 'd',
        Op::Change => 'c',
        Op::Yank => 'y',
        Op::Indent => '>',
        Op::Outdent => '<',
    }
}

fn is_edit_key(key: &Key) -> bool {
    if is_ctrl_char(key, 'r') {
        return true;
    }
    matches!(
        plain_char(key),
        Some(
            'I' | 'A'
                | 'o'
                | 'O'
                | 'x'
                | 'X'
                | 'D'
                | 'C'
                | 'S'
                | 's'
                | 'r'
                | 'J'
                | 'u'
                | 'p'
                | 'P'
                | '~'
                | 'd'
                | 'c'
                | '>'
                | '<'
                | '.'
        )
    )
}

fn reverse_find(kind: FindKind) -> FindKind {
    match kind {
        FindKind::FFwd => FindKind::FBack,
        FindKind::FBack => FindKind::FFwd,
        FindKind::TFwd => FindKind::TBack,
        FindKind::TBack => FindKind::TFwd,
    }
}

fn arrow_as_motion(key: Key) -> Key {
    let c = match key.code {
        KeyCode::Left => 'h',
        KeyCode::Down => 'j',
        KeyCode::Up => 'k',
        KeyCode::Right => 'l',
        _ => return key,
    };
    Key {
        code: KeyCode::Char(c),
        ..key
    }
}

impl TextBuffer {
    pub(crate) fn handle_normal(&mut self, key: Key, page: u16) -> VimEvent {
        // The gate only looks at the first key of a command: once a command
        // is awaiting a follow-up character (a motion target, a replacement,
        // an object kind, ...), that follow-up can never itself be a mutation
        // the gate needs to recognise - whichever key could have started a
        // mutation was already stopped here. `i`/`a` are context-dependent:
        // they only insert/append (a mutation) with no operator pending and
        // outside Visual; as the start of a text-object prefix (after a `y`
        // operator, or inside Visual/VisualLine) they only ever select.
        if !self.editable()
            && self.awaiting == Awaiting::None
            && (is_edit_key(&key) || self.is_insert_prefix(&key))
        {
            return VimEvent::Unhandled { key };
        }

        if self.awaiting != Awaiting::None {
            return self.resolve_awaiting(key, page);
        }
        let key = arrow_as_motion(key);

        if let Some((op, _)) = self.op {
            if is_plain_char(&key, op_char(op)) {
                let total = self.effective_count().unwrap_or(1);
                self.op = None;
                self.pending.clear();
                return self.apply_doubled(op, total);
            }
            if matches!(op, Op::Indent | Op::Outdent) {
                self.cancel_pending();
                return VimEvent::Unhandled { key };
            }
        }

        if let Some(c) = plain_char(&key)
            && c.is_ascii_digit()
        {
            let d = c.to_digit(10).unwrap();
            if d != 0 || self.count.is_some() {
                self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(d));
                self.pending.push(c);
                return VimEvent::None;
            }
        }

        let event = self.dispatch_command(key, page);
        // A fully resolved command (no operator or awaiting left pending,
        // and still in Normal/Visual - `/` and `:` just moved `pending` into
        // a prompt and must keep it) never needs to keep showing a leading
        // count or operator letter; clearing it here (rather than in every
        // handler that can finish a command) is what lets `is_idle` see
        // straight through a counted motion or edit like `6l` or `2x`,
        // which otherwise would never finish recording a change for `.` to
        // replay.
        if self.op.is_none()
            && self.awaiting == Awaiting::None
            && !matches!(self.mode, VimMode::Search | VimMode::Command)
        {
            self.pending.clear();
        }
        event
    }

    /// `i`/`a` are a mutation (entering Insert) only when no operator is
    /// pending and we are not in Visual/VisualLine; otherwise they start a
    /// text-object selection, which a pending `y`, or a plain Visual
    /// selection, can complete without ever changing the buffer.
    fn is_insert_prefix(&self, key: &Key) -> bool {
        (is_plain_char(key, 'i') || is_plain_char(key, 'a'))
            && self.op.is_none()
            && !matches!(self.mode, VimMode::Visual | VimMode::VisualLine)
    }

    fn cancel_pending(&mut self) {
        self.op = None;
        self.count = None;
        self.pending.clear();
        self.awaiting = Awaiting::None;
    }

    fn dispatch_command(&mut self, key: Key, page: u16) -> VimEvent {
        if matches!(key.code, KeyCode::Enter) && matches!(self.mode, VimMode::Normal) {
            self.count = None;
            return if self.editable() {
                VimEvent::Submit
            } else {
                VimEvent::Unhandled { key }
            };
        }

        if matches!(key.code, KeyCode::Esc) {
            if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
                self.mode = VimMode::Normal;
                self.visual_anchor = None;
                self.cancel_pending();
                return VimEvent::ModeChanged;
            }
            self.cancel_pending();
            return VimEvent::None;
        }

        if matches!(self.mode, VimMode::Normal) {
            if is_plain_char(&key, ':') {
                self.mode = VimMode::Command;
                self.pending = ":".to_string();
                self.count = None;
                return VimEvent::ModeChanged;
            }
            if is_plain_char(&key, '/') {
                self.mode = VimMode::Search;
                self.search_forward = true;
                self.pending = "/".to_string();
                self.count = None;
                return VimEvent::ModeChanged;
            }
            if is_plain_char(&key, '?') {
                self.mode = VimMode::Search;
                self.search_forward = false;
                self.pending = "?".to_string();
                self.count = None;
                return VimEvent::ModeChanged;
            }
        }

        if is_plain_char(&key, 'v') {
            self.count = None;
            if matches!(self.mode, VimMode::Visual) {
                self.mode = VimMode::Normal;
                self.visual_anchor = None;
            } else {
                self.mode = VimMode::Visual;
                self.visual_anchor = Some(self.cursor);
            }
            return VimEvent::ModeChanged;
        }
        if is_plain_char(&key, 'V') {
            self.count = None;
            if matches!(self.mode, VimMode::VisualLine) {
                self.mode = VimMode::Normal;
                self.visual_anchor = None;
            } else {
                self.mode = VimMode::VisualLine;
                self.visual_anchor = Some(self.cursor);
            }
            return VimEvent::ModeChanged;
        }

        if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            if is_plain_char(&key, 'd') {
                return self.visual_apply(Op::Delete);
            }
            if is_plain_char(&key, 'c') {
                return self.visual_apply(Op::Change);
            }
            if is_plain_char(&key, 'y') {
                return self.visual_apply(Op::Yank);
            }
            if is_plain_char(&key, '>') {
                return self.visual_apply(Op::Indent);
            }
            if is_plain_char(&key, '<') {
                return self.visual_apply(Op::Outdent);
            }
            if is_plain_char(&key, 'i') {
                self.awaiting = Awaiting::Object(true);
                self.count = None;
                self.pending.push('i');
                return VimEvent::None;
            }
            if is_plain_char(&key, 'a') {
                self.awaiting = Awaiting::Object(false);
                self.count = None;
                self.pending.push('a');
                return VimEvent::None;
            }
        }

        if matches!(self.mode, VimMode::Normal) {
            if is_plain_char(&key, 'd') {
                self.start_op(Op::Delete);
                self.pending.push('d');
                return VimEvent::None;
            }
            if is_plain_char(&key, 'c') {
                self.start_op(Op::Change);
                self.pending.push('c');
                return VimEvent::None;
            }
            if is_plain_char(&key, 'y') {
                self.start_op(Op::Yank);
                self.pending.push('y');
                return VimEvent::None;
            }
            if is_plain_char(&key, '>') {
                self.start_op(Op::Indent);
                self.pending.push('>');
                return VimEvent::None;
            }
            if is_plain_char(&key, '<') {
                self.start_op(Op::Outdent);
                self.pending.push('<');
                return VimEvent::None;
            }
            if is_plain_char(&key, 'i') && self.op.is_none() {
                self.push_undo();
                self.mode = VimMode::Insert;
                self.cursor = self.clamp_for_mode(self.cursor);
                self.sync_desired_col();
                self.count = None;
                return VimEvent::ModeChanged;
            }
            if is_plain_char(&key, 'a') && self.op.is_none() {
                self.push_undo();
                self.mode = VimMode::Insert;
                let col = self.cursor.col
                    + if self.line_len(self.cursor.line) > 0 {
                        1
                    } else {
                        0
                    };
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line,
                    col,
                });
                self.sync_desired_col();
                self.count = None;
                return VimEvent::ModeChanged;
            }
            if is_plain_char(&key, 'i') || is_plain_char(&key, 'a') {
                let inner = is_plain_char(&key, 'i');
                self.awaiting = Awaiting::Object(inner);
                self.pending.push(if inner { 'i' } else { 'a' });
                return VimEvent::None;
            }
            if is_plain_char(&key, 'I') && self.op.is_none() {
                self.push_undo();
                self.mode = VimMode::Insert;
                let col = text::first_non_blank(&self.lines[self.cursor.line]);
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line,
                    col,
                });
                self.sync_desired_col();
                self.count = None;
                return VimEvent::ModeChanged;
            }
            if is_plain_char(&key, 'A') && self.op.is_none() {
                self.push_undo();
                self.mode = VimMode::Insert;
                let col = self.line_len(self.cursor.line);
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line,
                    col,
                });
                self.sync_desired_col();
                self.count = None;
                return VimEvent::ModeChanged;
            }
            if is_plain_char(&key, 'o') && self.op.is_none() {
                self.push_undo();
                self.lines.insert(self.cursor.line + 1, String::new());
                self.mode = VimMode::Insert;
                self.cursor = Pos {
                    line: self.cursor.line + 1,
                    col: 0,
                };
                self.sync_desired_col();
                self.count = None;
                return VimEvent::Changed;
            }
            if is_plain_char(&key, 'O') && self.op.is_none() {
                self.push_undo();
                self.lines.insert(self.cursor.line, String::new());
                self.mode = VimMode::Insert;
                self.cursor = Pos {
                    line: self.cursor.line,
                    col: 0,
                };
                self.sync_desired_col();
                self.count = None;
                return VimEvent::Changed;
            }
            if is_plain_char(&key, 'x') && self.op.is_none() {
                let count = self.effective_count().unwrap_or(1);
                return self.delete_chars_fwd(count);
            }
            if is_plain_char(&key, 'X') && self.op.is_none() {
                let count = self.effective_count().unwrap_or(1);
                return self.delete_chars_back(count);
            }
            if is_plain_char(&key, 'D') && self.op.is_none() {
                self.count = None;
                return self.delete_to_eol(false);
            }
            if is_plain_char(&key, 'C') && self.op.is_none() {
                self.count = None;
                return self.delete_to_eol(true);
            }
            if is_plain_char(&key, 'S') && self.op.is_none() {
                let count = self.effective_count().unwrap_or(1);
                return self.apply_doubled(Op::Change, count);
            }
            if is_plain_char(&key, 's') && self.op.is_none() {
                let count = self.effective_count().unwrap_or(1);
                return self.delete_chars_fwd_insert(count);
            }
            if is_plain_char(&key, 'r') && self.op.is_none() {
                self.awaiting = Awaiting::Replace;
                self.pending.push('r');
                return VimEvent::None;
            }
            if is_plain_char(&key, 'J') && self.op.is_none() {
                let count = self.effective_count().unwrap_or(1);
                return self.join_lines(count);
            }
            if is_plain_char(&key, 'u') && self.op.is_none() {
                self.count = None;
                return self.undo();
            }
            if is_ctrl_char(&key, 'r') && self.op.is_none() {
                self.count = None;
                return self.redo();
            }
            if is_plain_char(&key, '.') && self.op.is_none() {
                return self.replay_last_change();
            }
            if is_plain_char(&key, 'p') && self.op.is_none() {
                self.count = None;
                return self.put(false);
            }
            if is_plain_char(&key, 'P') && self.op.is_none() {
                self.count = None;
                return self.put(true);
            }
            if is_plain_char(&key, '~') && self.op.is_none() {
                let count = self.effective_count().unwrap_or(1);
                return self.toggle_case(count);
            }
        }

        self.dispatch_motion(key, page)
    }

    /// Replays the last change's recorded keys. A count typed before `.`
    /// replaces any leading count digits of the original recording (vim's
    /// `3.` repeats the change with a count of 3, regardless of the count it
    /// was first made with); with no new count, the original is replayed
    /// unchanged.
    fn replay_last_change(&mut self) -> VimEvent {
        let new_count = self.count.take();
        let Some(keys) = self.last_change.clone() else {
            return VimEvent::None;
        };
        let keys = match new_count {
            Some(n) => {
                let digit_str = n.to_string();
                let digits = digit_str.chars().map(|c| Key {
                    code: KeyCode::Char(c),
                    mods: Mods::default(),
                });
                let rest = keys
                    .into_iter()
                    .skip_while(|k| matches!(plain_char(k), Some(c) if c.is_ascii_digit()));
                digits.chain(rest).collect()
            }
            None => keys,
        };
        self.replaying = true;
        let mut last = VimEvent::None;
        for k in keys {
            last = self.handle(k, 0);
        }
        self.replaying = false;
        last
    }

    fn visual_apply(&mut self, op: Op) -> VimEvent {
        let Some(anchor) = self.visual_anchor else {
            return VimEvent::None;
        };
        let linewise = matches!(self.mode, VimMode::VisualLine);
        let (from, to) = crate::order(anchor, self.cursor);
        self.mode = VimMode::Normal;
        self.visual_anchor = None;
        self.count = None;
        if linewise {
            self.push_undo();
            self.op_linewise(op, from.line, to.line)
        } else {
            self.push_undo();
            let to_inclusive = Pos {
                line: to.line,
                col: to.col + 1,
            };
            self.op_charwise(op, from, to_inclusive)
        }
    }

    fn dispatch_motion(&mut self, key: Key, page: u16) -> VimEvent {
        if let Some(c) = plain_char(&key) {
            match c {
                'h' => {
                    let n = self.effective_count().unwrap_or(1) as usize;
                    let col = self.cursor.col.saturating_sub(n);
                    return self.apply_motion(
                        Pos {
                            line: self.cursor.line,
                            col,
                        },
                        false,
                        false,
                    );
                }
                'l' => {
                    let n = self.effective_count().unwrap_or(1) as usize;
                    let max = self.line_len(self.cursor.line).saturating_sub(1);
                    let col = (self.cursor.col + n).min(max);
                    return self.apply_motion(
                        Pos {
                            line: self.cursor.line,
                            col,
                        },
                        false,
                        false,
                    );
                }
                'j' => {
                    let n = self.effective_count().unwrap_or(1) as usize;
                    let line = (self.cursor.line + n).min(self.lines.len() - 1);
                    let col = self.resolve_desired_col(line);
                    return self.apply_vertical(Pos { line, col }, true);
                }
                'k' => {
                    let n = self.effective_count().unwrap_or(1) as usize;
                    let line = self.cursor.line.saturating_sub(n);
                    let col = self.resolve_desired_col(line);
                    return self.apply_vertical(Pos { line, col }, true);
                }
                '0' => {
                    self.count = None;
                    return self.apply_motion(
                        Pos {
                            line: self.cursor.line,
                            col: 0,
                        },
                        false,
                        false,
                    );
                }
                '^' => {
                    self.count = None;
                    let col = text::first_non_blank(&self.lines[self.cursor.line]);
                    return self.apply_motion(
                        Pos {
                            line: self.cursor.line,
                            col,
                        },
                        false,
                        false,
                    );
                }
                '$' => {
                    let n = self.effective_count().unwrap_or(1) as usize;
                    let line = (self.cursor.line + n - 1).min(self.lines.len() - 1);
                    let col = text::last_col(&self.lines[line]);
                    let was_op = self.op.is_some();
                    let event = self.apply_motion(Pos { line, col }, true, false);
                    if !was_op {
                        self.desired_col = DesiredCol::End;
                    }
                    return event;
                }
                'w' | 'W' => {
                    let n = self.effective_count().unwrap_or(1);
                    let big = c == 'W';
                    if matches!(self.op, Some((Op::Change, _)))
                        && !self.is_blank_at(self.cursor, big)
                    {
                        // vim's "cw acts like ce" special case: when the
                        // cursor is on a word, `cw`/`cW` change only to the
                        // end of it, not through the whitespace after.
                        let target = self.word_end_fwd(self.cursor, n, big);
                        return self.apply_motion(target, true, false);
                    }
                    let target = self.word_fwd(self.cursor, n, big);
                    return self.apply_motion(target, false, false);
                }
                'b' | 'B' => {
                    let n = self.effective_count().unwrap_or(1);
                    let target = self.word_bwd(self.cursor, n, c == 'B');
                    return self.apply_motion(target, false, false);
                }
                'e' | 'E' => {
                    let n = self.effective_count().unwrap_or(1);
                    let target = self.word_end_fwd(self.cursor, n, c == 'E');
                    return self.apply_motion(target, true, false);
                }
                '{' => {
                    let n = self.effective_count().unwrap_or(1);
                    let target = self.paragraph_motion(self.cursor, n, false);
                    return self.apply_motion(target, false, true);
                }
                '}' => {
                    let n = self.effective_count().unwrap_or(1);
                    let target = self.paragraph_motion(self.cursor, n, true);
                    return self.apply_motion(target, false, true);
                }
                '%' => {
                    self.count = None;
                    return match self.match_bracket(self.cursor) {
                        Some(target) => self.apply_motion(target, true, false),
                        None => {
                            self.cancel_pending();
                            VimEvent::Unhandled { key }
                        }
                    };
                }
                'f' | 'F' | 't' | 'T' => {
                    let kind = match c {
                        'f' => FindKind::FFwd,
                        'F' => FindKind::FBack,
                        't' => FindKind::TFwd,
                        _ => FindKind::TBack,
                    };
                    self.awaiting = Awaiting::Find(kind);
                    self.pending.push(c);
                    return VimEvent::None;
                }
                ';' => {
                    let count = self.effective_count().unwrap_or(1);
                    self.count = None;
                    return match self.last_find {
                        Some((kind, ch)) => self.resolve_find(kind, ch, count, key),
                        None => VimEvent::None,
                    };
                }
                ',' => {
                    let count = self.effective_count().unwrap_or(1);
                    self.count = None;
                    return match self.last_find {
                        Some((kind, ch)) => self.resolve_find(reverse_find(kind), ch, count, key),
                        None => VimEvent::None,
                    };
                }
                'H' => {
                    let n = self.effective_count();
                    let height = self.visible_height(page);
                    let offset = n
                        .map(|c| (c as usize).saturating_sub(1))
                        .unwrap_or(0)
                        .min(height - 1);
                    let line = self.top_line + offset;
                    let col = text::first_non_blank(&self.lines[line]);
                    return self.apply_motion(Pos { line, col }, false, true);
                }
                'M' => {
                    self.count = None;
                    let height = self.visible_height(page);
                    let line = self.top_line + (height - 1) / 2;
                    let col = text::first_non_blank(&self.lines[line]);
                    return self.apply_motion(Pos { line, col }, false, true);
                }
                'L' => {
                    let n = self.effective_count();
                    let height = self.visible_height(page);
                    let offset = n
                        .map(|c| (c as usize).saturating_sub(1))
                        .unwrap_or(0)
                        .min(height - 1);
                    let line = self.top_line + height - 1 - offset;
                    let col = text::first_non_blank(&self.lines[line]);
                    return self.apply_motion(Pos { line, col }, false, true);
                }
                '*' => {
                    self.count = None;
                    return self.search_word_under_cursor(key);
                }
                'n' => {
                    let count = self.effective_count().unwrap_or(1);
                    return self.repeat_search(count, self.search_forward_for_n());
                }
                'N' => {
                    let count = self.effective_count().unwrap_or(1);
                    return self.repeat_search(count, !self.search_forward_for_n());
                }
                'g' => {
                    self.awaiting = Awaiting::G;
                    self.pending.push('g');
                    return VimEvent::None;
                }
                'G' => {
                    let n = self.effective_count();
                    let line = n
                        .map(|c| (c as usize).saturating_sub(1))
                        .unwrap_or(self.lines.len() - 1)
                        .min(self.lines.len() - 1);
                    let col = text::first_non_blank(&self.lines[line]);
                    return self.apply_motion(Pos { line, col }, false, true);
                }
                'z' => {
                    self.awaiting = Awaiting::Z;
                    self.pending.push('z');
                    return VimEvent::None;
                }
                _ => {}
            }
        }

        if is_ctrl_char(&key, 'd')
            || is_ctrl_char(&key, 'u')
            || is_ctrl_char(&key, 'f')
            || is_ctrl_char(&key, 'b')
        {
            self.count = None;
            let full = is_ctrl_char(&key, 'f') || is_ctrl_char(&key, 'b');
            let down = is_ctrl_char(&key, 'd') || is_ctrl_char(&key, 'f');
            let amount = if full {
                page.max(1) as usize
            } else {
                (page.max(1) as usize) / 2
            };
            let amount = amount.max(1);
            let line = if down {
                (self.cursor.line + amount).min(self.lines.len() - 1)
            } else {
                self.cursor.line.saturating_sub(amount)
            };
            let col = self.resolve_desired_col(line);
            return self.apply_vertical(Pos { line, col }, true);
        }

        self.cancel_pending();
        VimEvent::Unhandled { key }
    }

    fn search_forward_for_n(&self) -> bool {
        self.last_search.as_ref().map(|s| s.forward).unwrap_or(true)
    }

    fn repeat_search(&mut self, count: u32, forward: bool) -> VimEvent {
        let Some(pattern) = self.last_search.as_ref().map(|s| s.pattern.clone()) else {
            return VimEvent::None;
        };
        let mut pos = self.cursor;
        for _ in 0..count.max(1) {
            match self.search_from(pos, &pattern, forward) {
                Some(p) => pos = p,
                None => break,
            }
        }
        self.apply_motion(pos, false, false)
    }

    fn search_word_under_cursor(&mut self, key: Key) -> VimEvent {
        let line = &self.lines[self.cursor.line];
        if text::len(line) == 0 {
            return VimEvent::Unhandled { key };
        }
        if text::class(text::grapheme_at(line, self.cursor.col).unwrap()) != text::Class::Word {
            return VimEvent::Unhandled { key };
        }
        let (s, e) = self.word_object(self.cursor, 1, false);
        let pattern = self.char_range_text(
            s,
            Pos {
                line: e.line,
                col: e.col + 1,
            },
        );
        self.last_search = Some(crate::SearchState {
            pattern: pattern.clone(),
            forward: true,
        });
        match self.search_from(self.cursor, &pattern, true) {
            Some(target) => self.apply_motion(target, false, false),
            None => VimEvent::None,
        }
    }

    fn search_from(&self, from: Pos, pattern: &str, forward: bool) -> Option<Pos> {
        if pattern.is_empty() {
            return None;
        }
        let n = self.lines.len();
        if forward {
            for i in 0..=n {
                let line = (from.line + i) % n;
                let matches = crate::find_matches(&self.lines[line], pattern);
                let start_col = if i == 0 { from.col + 1 } else { 0 };
                if let Some(m) = matches.iter().find(|r| r.start >= start_col) {
                    return Some(Pos { line, col: m.start });
                }
            }
            None
        } else {
            for i in 0..=n {
                let line = (from.line + n - i) % n;
                let matches = crate::find_matches(&self.lines[line], pattern);
                let end_col = if i == 0 { from.col } else { usize::MAX };
                if let Some(m) = matches.iter().rev().find(|r| r.start < end_col) {
                    return Some(Pos { line, col: m.start });
                }
            }
            None
        }
    }

    fn resolve_find(&mut self, kind: FindKind, target: char, count: u32, key: Key) -> VimEvent {
        let (till, forward) = match kind {
            FindKind::FFwd => (false, true),
            FindKind::TFwd => (true, true),
            FindKind::FBack => (false, false),
            FindKind::TBack => (true, false),
        };
        match self.find_char_line(self.cursor, target, count.max(1), till, forward) {
            Some(pos) => self.apply_motion(pos, forward, false),
            None => {
                self.cancel_pending();
                VimEvent::Unhandled { key }
            }
        }
    }

    fn resolve_awaiting(&mut self, key: Key, page: u16) -> VimEvent {
        match self.awaiting {
            Awaiting::G => {
                self.awaiting = Awaiting::None;
                let count = self.effective_count();
                self.pending.clear();
                if is_plain_char(&key, 'g') {
                    let line = count
                        .map(|c| (c as usize).saturating_sub(1))
                        .unwrap_or(0)
                        .min(self.lines.len() - 1);
                    let col = text::first_non_blank(&self.lines[line]);
                    self.apply_motion(Pos { line, col }, false, true)
                } else if is_plain_char(&key, 'j') {
                    let target =
                        self.gj_gk(self.cursor, count.unwrap_or(1), true, self.desired_col);
                    self.apply_vertical(target, false)
                } else if is_plain_char(&key, 'k') {
                    let target =
                        self.gj_gk(self.cursor, count.unwrap_or(1), false, self.desired_col);
                    self.apply_vertical(target, false)
                } else {
                    self.cancel_pending();
                    VimEvent::Unhandled { key }
                }
            }
            Awaiting::Z => {
                self.awaiting = Awaiting::None;
                self.count = None;
                self.pending.clear();
                if is_plain_char(&key, 'z') {
                    let height = (page as usize).max(1);
                    self.top_line = self.cursor.line.saturating_sub((height - 1) / 2);
                    self.clamp_top_line();
                    let col = text::first_non_blank(&self.lines[self.cursor.line]);
                    let moved = col != self.cursor.col;
                    self.cursor.col = col;
                    self.sync_desired_col();
                    if moved {
                        VimEvent::Moved
                    } else {
                        VimEvent::None
                    }
                } else {
                    self.op = None;
                    VimEvent::Unhandled { key }
                }
            }
            Awaiting::Find(kind) => {
                self.awaiting = Awaiting::None;
                let count = self.effective_count().unwrap_or(1);
                let Some(target) = plain_char(&key) else {
                    self.cancel_pending();
                    return VimEvent::Unhandled { key };
                };
                self.pending.clear();
                self.last_find = Some((kind, target));
                self.resolve_find(kind, target, count, key)
            }
            Awaiting::Replace => {
                self.awaiting = Awaiting::None;
                let count = self.effective_count().unwrap_or(1);
                self.pending.clear();
                match key.code {
                    KeyCode::Char(c) if no_mods(&key.mods) => self.replace_char(c, count),
                    KeyCode::Esc => VimEvent::None,
                    _ => VimEvent::Unhandled { key },
                }
            }
            Awaiting::Object(inner) => self.resolve_object(key, inner, page),
            Awaiting::None => VimEvent::None,
        }
    }

    fn resolve_object(&mut self, key: Key, inner: bool, _page: u16) -> VimEvent {
        self.awaiting = Awaiting::None;
        let count = self.effective_count().unwrap_or(1);
        let Some(c) = plain_char(&key) else {
            self.cancel_pending();
            return VimEvent::Unhandled { key };
        };
        self.pending.clear();
        match c {
            'w' => {
                let (s, e) = self.word_object(self.cursor, count, !inner);
                self.apply_object(s, e, false)
            }
            '"' => {
                let line = self.cursor.line;
                match self.quote_pair(self.cursor, '"') {
                    Some((o, cl)) if !inner => {
                        self.apply_object(Pos { line, col: o }, Pos { line, col: cl }, false)
                    }
                    Some((o, cl)) if cl > o + 1 => self.apply_object(
                        Pos { line, col: o + 1 },
                        Pos { line, col: cl - 1 },
                        false,
                    ),
                    Some(_) => {
                        self.op = None;
                        VimEvent::None
                    }
                    None => {
                        self.op = None;
                        VimEvent::Unhandled { key }
                    }
                }
            }
            '(' | ')' => self.resolve_bracket_object('(', ')', inner, count, key),
            '{' | '}' => self.resolve_bracket_object('{', '}', inner, count, key),
            'p' => {
                let (s, e) = self.paragraph_bounds(self.cursor.line, !inner);
                self.apply_object(
                    Pos { line: s, col: 0 },
                    Pos {
                        line: e,
                        col: text::last_col(&self.lines[e]),
                    },
                    true,
                )
            }
            _ => {
                self.op = None;
                VimEvent::Unhandled { key }
            }
        }
    }

    fn resolve_bracket_object(
        &mut self,
        open: char,
        close: char,
        inner: bool,
        count: u32,
        key: Key,
    ) -> VimEvent {
        match self.enclosing_pair(self.cursor, open, close, count) {
            Some((o, c)) => {
                if inner {
                    let start = self.step_fwd(o).unwrap_or(o);
                    if (start.line, start.col) < (c.line, c.col) {
                        let end = self.step_back(c).unwrap_or(c);
                        self.apply_object(start, end, false)
                    } else {
                        self.op = None;
                        VimEvent::None
                    }
                } else {
                    self.apply_object(o, c, false)
                }
            }
            None => {
                self.op = None;
                VimEvent::Unhandled { key }
            }
        }
    }

    /// Insert-mode keys never push their own undo snapshot: `push_undo` runs
    /// once when Insert is entered (`i`/`a`/`I`/`A`/`o`/`O`, or a `c`-family
    /// operator), so the whole session - typing, backspacing, Enter - undoes
    /// as the single change vim makes it.
    pub(crate) fn handle_insert(&mut self, key: Key) -> VimEvent {
        match key.code {
            KeyCode::Esc => {
                self.mode = VimMode::Normal;
                if self.cursor.col > 0 {
                    self.cursor.col -= 1;
                }
                self.cursor = self.clamp_for_mode(self.cursor);
                self.sync_desired_col();
                VimEvent::ModeChanged
            }
            KeyCode::Char(c) if no_mods(&key.mods) => {
                let end = self.insert_text_at(self.cursor, &c.to_string());
                self.cursor = self.clamp_for_mode(end);
                self.sync_desired_col();
                VimEvent::Changed
            }
            KeyCode::Enter => {
                let end = self.insert_text_at(self.cursor, "\n");
                self.cursor = self.clamp_for_mode(end);
                self.sync_desired_col();
                VimEvent::Changed
            }
            KeyCode::Tab => {
                let end = self.insert_text_at(self.cursor, "\t");
                self.cursor = self.clamp_for_mode(end);
                self.sync_desired_col();
                VimEvent::Changed
            }
            KeyCode::Backspace => {
                if self.cursor.col > 0 {
                    let from = Pos {
                        line: self.cursor.line,
                        col: self.cursor.col - 1,
                    };
                    self.delete_char_range(from, self.cursor);
                    self.cursor = self.clamp_for_mode(from);
                    self.sync_desired_col();
                    VimEvent::Changed
                } else if self.cursor.line > 0 {
                    let prev_len = self.line_len(self.cursor.line - 1);
                    let from = Pos {
                        line: self.cursor.line - 1,
                        col: prev_len,
                    };
                    let to = Pos {
                        line: self.cursor.line,
                        col: 0,
                    };
                    self.delete_char_range(from, to);
                    self.cursor = self.clamp_for_mode(from);
                    self.sync_desired_col();
                    VimEvent::Changed
                } else {
                    VimEvent::None
                }
            }
            KeyCode::Delete => {
                let len = self.line_len(self.cursor.line);
                if self.cursor.col < len {
                    let to = Pos {
                        line: self.cursor.line,
                        col: self.cursor.col + 1,
                    };
                    self.delete_char_range(self.cursor, to);
                    VimEvent::Changed
                } else if self.cursor.line + 1 < self.lines.len() {
                    let to = Pos {
                        line: self.cursor.line + 1,
                        col: 0,
                    };
                    self.delete_char_range(self.cursor, to);
                    VimEvent::Changed
                } else {
                    VimEvent::None
                }
            }
            KeyCode::Left => {
                let col = self.cursor.col.saturating_sub(1);
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line,
                    col,
                });
                self.sync_desired_col();
                VimEvent::Moved
            }
            KeyCode::Right => {
                let col = self.cursor.col + 1;
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line,
                    col,
                });
                self.sync_desired_col();
                VimEvent::Moved
            }
            KeyCode::Up if self.cursor.line > 0 => {
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line - 1,
                    col: self.cursor.col,
                });
                VimEvent::Moved
            }
            KeyCode::Down if self.cursor.line + 1 < self.lines.len() => {
                self.cursor = self.clamp_for_mode(Pos {
                    line: self.cursor.line + 1,
                    col: self.cursor.col,
                });
                VimEvent::Moved
            }
            _ => VimEvent::Unhandled { key },
        }
    }

    pub(crate) fn handle_search(&mut self, key: Key) -> VimEvent {
        match key.code {
            KeyCode::Esc => {
                self.mode = VimMode::Normal;
                self.pending.clear();
                VimEvent::ModeChanged
            }
            KeyCode::Enter => {
                let pattern = self.pending[1..].to_string();
                self.mode = VimMode::Normal;
                self.pending.clear();
                let pattern = if pattern.is_empty() {
                    self.last_search
                        .as_ref()
                        .map(|s| s.pattern.clone())
                        .unwrap_or_default()
                } else {
                    pattern
                };
                if !pattern.is_empty() {
                    self.last_search = Some(crate::SearchState {
                        pattern: pattern.clone(),
                        forward: self.search_forward,
                    });
                    if let Some(target) =
                        self.search_from(self.cursor, &pattern, self.search_forward)
                    {
                        self.cursor = self.clamp_for_mode(target);
                    }
                }
                VimEvent::ModeChanged
            }
            KeyCode::Backspace => {
                if self.pending.len() > 1 {
                    self.pending.pop();
                } else {
                    self.mode = VimMode::Normal;
                    self.pending.clear();
                }
                VimEvent::None
            }
            KeyCode::Char(c) if no_mods(&key.mods) => {
                self.pending.push(c);
                VimEvent::None
            }
            _ => VimEvent::Unhandled { key },
        }
    }

    pub(crate) fn handle_command(&mut self, key: Key) -> VimEvent {
        match key.code {
            KeyCode::Esc => {
                self.mode = VimMode::Normal;
                self.pending.clear();
                VimEvent::ModeChanged
            }
            KeyCode::Enter => {
                let text = self.pending[1..].to_string();
                self.mode = VimMode::Normal;
                self.pending.clear();
                VimEvent::Command { text }
            }
            KeyCode::Backspace => {
                if self.pending.len() > 1 {
                    self.pending.pop();
                } else {
                    self.mode = VimMode::Normal;
                    self.pending.clear();
                }
                VimEvent::None
            }
            KeyCode::Char(c) if no_mods(&key.mods) => {
                self.pending.push(c);
                VimEvent::None
            }
            _ => VimEvent::Unhandled { key },
        }
    }
}
