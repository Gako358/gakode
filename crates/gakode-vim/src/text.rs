use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    Blank,
    Word,
    Punct,
}

pub(crate) fn class(g: &str) -> Class {
    match g.chars().next() {
        Some(c) if c.is_whitespace() => Class::Blank,
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Punct,
    }
}

/// Splits `line` into the units `Pos::col` counts.
pub fn graphemes(line: &str) -> impl Iterator<Item = &str> {
    line.graphemes(true)
}

pub(crate) fn len(line: &str) -> usize {
    line.graphemes(true).count()
}

pub(crate) fn grapheme_at(line: &str, col: usize) -> Option<&str> {
    line.graphemes(true).nth(col)
}

pub(crate) fn byte_at(line: &str, col: usize) -> usize {
    for (n, (i, _)) in line.grapheme_indices(true).enumerate() {
        if n == col {
            return i;
        }
    }
    line.len()
}

pub(crate) fn first_non_blank(line: &str) -> usize {
    for (i, g) in line.graphemes(true).enumerate() {
        if class(g) != Class::Blank {
            return i;
        }
    }
    0
}

pub(crate) fn last_col(line: &str) -> usize {
    len(line).saturating_sub(1)
}

pub(crate) fn is_blank(line: &str) -> bool {
    line.graphemes(true).all(|g| class(g) == Class::Blank)
}

pub(crate) fn grapheme_width(g: &str) -> usize {
    UnicodeWidthStr::width(g).max(1)
}
