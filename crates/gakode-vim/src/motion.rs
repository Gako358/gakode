use crate::DesiredCol;
use crate::Pos;
use crate::TextBuffer;
use crate::text::{self, Class};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    Blank,
    Word,
    Punct,
    Empty,
}

impl TextBuffer {
    pub(crate) fn line_len(&self, line: usize) -> usize {
        text::len(&self.lines[line])
    }

    /// Whether `pos` sits on blank (or empty-line) ground, for the `cw`/`cW`
    /// special case: they act like `ce`/`cE` only when the cursor starts on
    /// a word.
    pub(crate) fn is_blank_at(&self, pos: Pos, big: bool) -> bool {
        matches!(self.slot_at(pos, big), Slot::Blank | Slot::Empty)
    }

    fn slot_at(&self, pos: Pos, big: bool) -> Slot {
        let line = &self.lines[pos.line];
        if text::len(line) == 0 {
            return Slot::Empty;
        }
        let g = text::grapheme_at(line, pos.col).expect("col within line");
        let class = text::class(g);
        if big {
            if class == Class::Blank {
                Slot::Blank
            } else {
                Slot::Word
            }
        } else {
            match class {
                Class::Blank => Slot::Blank,
                Class::Word => Slot::Word,
                Class::Punct => Slot::Punct,
            }
        }
    }

    pub(crate) fn step_fwd(&self, pos: Pos) -> Option<Pos> {
        let len = self.line_len(pos.line);
        if len != 0 && pos.col + 1 < len {
            return Some(Pos {
                line: pos.line,
                col: pos.col + 1,
            });
        }
        if pos.line + 1 < self.lines.len() {
            Some(Pos {
                line: pos.line + 1,
                col: 0,
            })
        } else {
            None
        }
    }

    pub(crate) fn step_back(&self, pos: Pos) -> Option<Pos> {
        if pos.col > 0 {
            return Some(Pos {
                line: pos.line,
                col: pos.col - 1,
            });
        }
        if pos.line > 0 {
            let prev_len = self.line_len(pos.line - 1);
            let col = prev_len.saturating_sub(1);
            Some(Pos {
                line: pos.line - 1,
                col,
            })
        } else {
            None
        }
    }

    pub(crate) fn word_fwd(&self, from: Pos, count: u32, big: bool) -> Pos {
        let mut pos = from;
        for _ in 0..count.max(1) {
            let start = self.slot_at(pos, big);
            if !matches!(start, Slot::Blank) {
                loop {
                    match self.step_fwd(pos) {
                        Some(p) => {
                            pos = p;
                            if self.slot_at(pos, big) != start {
                                break;
                            }
                        }
                        None => return pos,
                    }
                }
            } else {
                match self.step_fwd(pos) {
                    Some(p) => pos = p,
                    None => return pos,
                }
            }
            while matches!(self.slot_at(pos, big), Slot::Blank) {
                match self.step_fwd(pos) {
                    Some(p) => pos = p,
                    None => return pos,
                }
            }
        }
        pos
    }

    pub(crate) fn word_end_fwd(&self, from: Pos, count: u32, big: bool) -> Pos {
        let mut pos = from;
        for _ in 0..count.max(1) {
            match self.step_fwd(pos) {
                Some(p) => pos = p,
                None => return pos,
            }
            while matches!(self.slot_at(pos, big), Slot::Blank | Slot::Empty) {
                match self.step_fwd(pos) {
                    Some(p) => pos = p,
                    None => return pos,
                }
            }
            let class = self.slot_at(pos, big);
            loop {
                match self.step_fwd(pos) {
                    Some(p) if self.slot_at(p, big) == class => pos = p,
                    _ => break,
                }
            }
        }
        pos
    }

    pub(crate) fn word_bwd(&self, from: Pos, count: u32, big: bool) -> Pos {
        let mut pos = from;
        for _ in 0..count.max(1) {
            match self.step_back(pos) {
                Some(p) => pos = p,
                None => return pos,
            }
            while matches!(self.slot_at(pos, big), Slot::Blank) {
                match self.step_back(pos) {
                    Some(p) => pos = p,
                    None => return pos,
                }
            }
            if matches!(self.slot_at(pos, big), Slot::Empty) {
                continue;
            }
            let class = self.slot_at(pos, big);
            loop {
                match self.step_back(pos) {
                    Some(p) if self.slot_at(p, big) == class => pos = p,
                    _ => break,
                }
            }
        }
        pos
    }

    fn char_at(&self, pos: Pos) -> Option<char> {
        let line = &self.lines[pos.line];
        text::grapheme_at(line, pos.col).and_then(|g| g.chars().next())
    }

    pub(crate) fn find_char_line(
        &self,
        from: Pos,
        target: char,
        count: u32,
        till: bool,
        forward: bool,
    ) -> Option<Pos> {
        let line = &self.lines[from.line];
        let len = text::len(line);
        let mut col = from.col;
        let mut found = 0;
        if forward {
            loop {
                if col + 1 >= len {
                    return None;
                }
                col += 1;
                if text::grapheme_at(line, col).and_then(|g| g.chars().next()) == Some(target) {
                    found += 1;
                    if found == count {
                        return Some(Pos {
                            line: from.line,
                            col: if till { col - 1 } else { col },
                        });
                    }
                }
            }
        } else {
            loop {
                if col == 0 {
                    return None;
                }
                col -= 1;
                if text::grapheme_at(line, col).and_then(|g| g.chars().next()) == Some(target) {
                    found += 1;
                    if found == count {
                        return Some(Pos {
                            line: from.line,
                            col: if till { col + 1 } else { col },
                        });
                    }
                }
            }
        }
    }

    pub(crate) fn match_bracket(&self, from: Pos) -> Option<Pos> {
        const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
        let line = &self.lines[from.line];
        let mut col = from.col;
        let len = text::len(line);
        let mut found = None;
        while col < len {
            if let Some(c) = text::grapheme_at(line, col).and_then(|g| g.chars().next())
                && let Some(&(o, cl)) = PAIRS.iter().find(|(o, cl)| *o == c || *cl == c)
            {
                found = Some((
                    Pos {
                        line: from.line,
                        col,
                    },
                    o,
                    cl,
                    o == c,
                ));
                break;
            }
            col += 1;
        }
        let (start, open, close, is_open) = found?;
        if is_open {
            let mut pos = start;
            let mut depth = 0;
            loop {
                pos = self.step_fwd(pos)?;
                match self.char_at(pos) {
                    Some(c) if c == open => depth += 1,
                    Some(c) if c == close => {
                        if depth == 0 {
                            return Some(pos);
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
        } else {
            let mut pos = start;
            let mut depth = 0;
            loop {
                pos = self.step_back(pos)?;
                match self.char_at(pos) {
                    Some(c) if c == close => depth += 1,
                    Some(c) if c == open => {
                        if depth == 0 {
                            return Some(pos);
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
        }
    }

    pub(crate) fn enclosing_pair(
        &self,
        from: Pos,
        open: char,
        close: char,
        levels: u32,
    ) -> Option<(Pos, Pos)> {
        let levels = levels.max(1);
        let mut start = from;
        let mut result = None;
        for i in 0..levels {
            let open_pos = self.backward_find_open(start, open, close)?;
            let close_pos = self.forward_find_close(open_pos, open, close)?;
            result = Some((open_pos, close_pos));
            if i + 1 < levels {
                start = self.step_back(open_pos)?;
            }
        }
        result
    }

    fn backward_find_open(&self, from: Pos, open: char, close: char) -> Option<Pos> {
        let mut pos = Some(from);
        let mut depth = 0;
        let mut first = true;
        while let Some(p) = pos {
            let ch = self.char_at(p);
            if ch == Some(close) && !first {
                depth += 1;
            } else if ch == Some(open) {
                if depth == 0 {
                    return Some(p);
                }
                depth -= 1;
            }
            first = false;
            pos = self.step_back(p);
        }
        None
    }

    fn forward_find_close(&self, from: Pos, open: char, close: char) -> Option<Pos> {
        let mut pos = Some(from);
        let mut depth = 0;
        let mut first = true;
        while let Some(p) = pos {
            let ch = self.char_at(p);
            if ch == Some(open) && !first {
                depth += 1;
            } else if ch == Some(close) {
                if depth == 0 {
                    return Some(p);
                }
                depth -= 1;
            }
            first = false;
            pos = self.step_fwd(p);
        }
        None
    }

    pub(crate) fn quote_pair(&self, from: Pos, quote: char) -> Option<(usize, usize)> {
        let line = &self.lines[from.line];
        let cols: Vec<usize> = (0..text::len(line))
            .filter(|&c| text::grapheme_at(line, c).and_then(|g| g.chars().next()) == Some(quote))
            .collect();
        let mut i = 0;
        while i + 1 < cols.len() {
            if from.col <= cols[i + 1] {
                return Some((cols[i], cols[i + 1]));
            }
            i += 2;
        }
        None
    }

    pub(crate) fn paragraph_bounds(&self, line: usize, outer: bool) -> (usize, usize) {
        let blank = text::is_blank(&self.lines[line]);
        let mut start = line;
        while start > 0 && text::is_blank(&self.lines[start - 1]) == blank {
            start -= 1;
        }
        let mut end = line;
        while end + 1 < self.lines.len() && text::is_blank(&self.lines[end + 1]) == blank {
            end += 1;
        }
        if outer {
            if end + 1 < self.lines.len() {
                while end + 1 < self.lines.len() && text::is_blank(&self.lines[end + 1]) != blank {
                    end += 1;
                }
            } else if start > 0 {
                while start > 0 && text::is_blank(&self.lines[start - 1]) != blank {
                    start -= 1;
                }
            }
        }
        (start, end)
    }

    pub(crate) fn word_object(&self, from: Pos, count: u32, outer: bool) -> (Pos, Pos) {
        let line = &self.lines[from.line];
        let len = text::len(line);
        if len == 0 {
            return (from, from);
        }
        let class_of = |c: usize| text::class(text::grapheme_at(line, c).unwrap());
        let start_class = class_of(from.col);
        let mut start = from.col;
        while start > 0 && class_of(start - 1) == start_class {
            start -= 1;
        }
        let mut end = from.col;
        while end + 1 < len && class_of(end + 1) == start_class {
            end += 1;
        }
        for _ in 1..count.max(1) {
            if end + 1 >= len {
                break;
            }
            let next_class = class_of(end + 1);
            while end + 1 < len && class_of(end + 1) == next_class {
                end += 1;
            }
        }
        if outer {
            if end + 1 < len
                && text::class(text::grapheme_at(line, end + 1).unwrap()) == Class::Blank
            {
                while end + 1 < len
                    && text::class(text::grapheme_at(line, end + 1).unwrap()) == Class::Blank
                {
                    end += 1;
                }
            } else if start_class != Class::Blank {
                while start > 0
                    && text::class(text::grapheme_at(line, start - 1).unwrap()) == Class::Blank
                {
                    start -= 1;
                }
            }
        }
        (
            Pos {
                line: from.line,
                col: start,
            },
            Pos {
                line: from.line,
                col: end,
            },
        )
    }

    /// Display-line up/down. Crossing into a different logical line uses the
    /// sticky `desired` column (the same one `j`/`k` use), so `gj`/`gk` also
    /// keep the wanted column across lines too short to hold it; moving
    /// between wrapped rows of the *same* line keeps the within-row offset,
    /// since that is inherent to the wrap, not a "short line" case.
    pub(crate) fn gj_gk(&self, from: Pos, count: u32, down: bool, desired: DesiredCol) -> Pos {
        let mut pos = from;
        for _ in 0..count.max(1) {
            let rows = self.display_rows(pos.line);
            let row_idx = rows.iter().position(|r| r.contains(&pos.col)).unwrap_or(0);
            let offset = pos.col - rows[row_idx].start;
            if down {
                if row_idx + 1 < rows.len() {
                    let r = &rows[row_idx + 1];
                    pos.col = (r.start + offset).min(r.end.saturating_sub(1).max(r.start));
                } else if pos.line + 1 < self.lines.len() {
                    pos.line += 1;
                    pos.col = self.resolve_desired(pos.line, desired);
                }
            } else if row_idx > 0 {
                let r = &rows[row_idx - 1];
                pos.col = (r.start + offset).min(r.end.saturating_sub(1).max(r.start));
            } else if pos.line > 0 {
                pos.line -= 1;
                pos.col = self.resolve_desired(pos.line, desired);
            }
        }
        pos
    }

    fn display_rows(&self, line: usize) -> Vec<std::ops::Range<usize>> {
        let text = &self.lines[line];
        let len = text::len(text);
        if len == 0 {
            return std::iter::once(0..0).collect();
        }
        let width = if self.width == 0 {
            usize::MAX
        } else {
            self.width as usize
        };
        let mut rows = Vec::new();
        let mut row_start = 0;
        let mut row_width = 0;
        for col in 0..len {
            let g = text::grapheme_at(text, col).unwrap();
            let w = text::grapheme_width(g);
            if row_width + w > width && col > row_start {
                rows.push(row_start..col);
                row_start = col;
                row_width = 0;
            }
            row_width += w;
        }
        rows.push(row_start..len);
        rows
    }

    pub(crate) fn paragraph_motion(&self, from: Pos, count: u32, forward: bool) -> Pos {
        let mut line = from.line;
        for _ in 0..count.max(1) {
            if forward {
                line = ((line + 1)..self.lines.len())
                    .find(|&l| text::is_blank(&self.lines[l]))
                    .unwrap_or(self.lines.len() - 1);
            } else if line > 0 {
                line = (0..line)
                    .rev()
                    .find(|&l| text::is_blank(&self.lines[l]))
                    .unwrap_or(0);
            }
        }
        Pos { line, col: 0 }
    }
}
