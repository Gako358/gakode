use gakode_kernels::printable_ascii_len;
use gakode_vim::graphemes;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

const TAB_CELLS: usize = 4;

pub fn cell_width(symbol: &str) -> usize {
    if symbol == "\t" {
        TAB_CELLS
    } else if symbol.starts_with(char::is_control) {
        1
    } else {
        Span::raw(symbol).width()
    }
}

/// A combining mark can join the last ASCII character into one grapheme, so this checks the
/// whole text, never just a prefix.
fn is_printable_ascii(text: &str) -> bool {
    printable_ascii_len(text.as_bytes()) == text.len()
}

/// The grapheme index each row of `text` starts at once wrapped to `width` cells. Breaks after
/// blanks where it can; blanks that do not fit stay at the end of their row.
pub fn row_starts(text: &str, width: u16) -> Vec<usize> {
    let width = width.max(1) as usize;
    if is_printable_ascii(text) {
        return ascii_row_starts(text.as_bytes(), width);
    }
    let mut starts = vec![0];
    let mut used = 0;
    let mut has_text = false;
    let mut word = None;
    for (i, symbol) in graphemes(text).enumerate() {
        let cells = cell_width(symbol);
        if matches!(symbol, " " | "\t") {
            used += cells;
            if has_text {
                word = Some((i + 1, used));
            }
            continue;
        }
        if cells > 0 && used > 0 && used + cells > width {
            let (start, before) = word.take().unwrap_or((i, used));
            starts.push(start);
            used -= before;
        }
        used += cells;
        has_text = true;
    }
    starts
}

/// Same algorithm as the general path, but every byte is one grapheme of cell width 1 (no
/// printable ASCII byte is a tab), so it loops over bytes directly instead of graphemes.
fn ascii_row_starts(bytes: &[u8], width: usize) -> Vec<usize> {
    if bytes.len() <= width {
        return vec![0];
    }
    let mut starts = vec![0];
    let mut used = 0;
    let mut has_text = false;
    let mut word = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b' ' {
            used += 1;
            if has_text {
                word = Some((i + 1, used));
            }
            continue;
        }
        if used > 0 && used + 1 > width {
            let (start, before) = word.take().unwrap_or((i, used));
            starts.push(start);
            used -= before;
        }
        used += 1;
        has_text = true;
    }
    starts
}

/// The style `line` gives each grapheme of `text`, the text it was built from; `line` may have
/// its tabs expanded to spaces.
pub fn styles(text: &str, line: &Line) -> Vec<Style> {
    let mut styled = line.styled_graphemes(Style::default());
    if is_printable_ascii(text) {
        // No printable ASCII byte is a tab, so each byte is one grapheme and one span entry.
        return (0..text.len())
            .map(|_| styled.next().map_or(Style::default(), |g| g.style))
            .collect();
    }
    graphemes(text)
        .map(|symbol| {
            let Some(first) = styled.next() else {
                return Style::default();
            };
            if symbol == "\t" && first.symbol != "\t" {
                styled.nth(TAB_CELLS - 2);
            }
            first.style
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_break_after_blanks_and_split_only_words_that_do_not_fit() {
        assert_eq!(row_starts("", 4), [0]);
        assert_eq!(row_starts("aaaa bbbb", 4), [0, 5]);
        assert_eq!(row_starts("aa bb cc", 5), [0, 6]);
        assert_eq!(row_starts("abcdefghij", 4), [0, 4, 8]);
        assert_eq!(row_starts("  abcdef", 4), [0, 4]);
        assert_eq!(row_starts("你好世界", 5), [0, 2]);
    }

    #[test]
    fn styles_stay_aligned_after_an_expanded_tab() {
        let red = Style::new().fg(ratatui::style::Color::Red);
        let line = Line::from(vec![Span::raw("a    "), Span::styled("b", red)]);
        assert_eq!(
            styles("a\tb", &line),
            [Style::default(), Style::default(), red]
        );
    }

    fn old_row_starts(text: &str, width: u16) -> Vec<usize> {
        let width = width.max(1) as usize;
        let mut starts = vec![0];
        let mut used = 0;
        let mut has_text = false;
        let mut word = None;
        for (i, symbol) in graphemes(text).enumerate() {
            let cells = cell_width(symbol);
            if matches!(symbol, " " | "\t") {
                used += cells;
                if has_text {
                    word = Some((i + 1, used));
                }
                continue;
            }
            if cells > 0 && used > 0 && used + cells > width {
                let (start, before) = word.take().unwrap_or((i, used));
                starts.push(start);
                used -= before;
            }
            used += cells;
            has_text = true;
        }
        starts
    }

    fn old_styles(text: &str, line: &Line) -> Vec<Style> {
        let mut styled = line.styled_graphemes(Style::default());
        graphemes(text)
            .map(|symbol| {
                let Some(first) = styled.next() else {
                    return Style::default();
                };
                if symbol == "\t" && first.symbol != "\t" {
                    styled.nth(TAB_CELLS - 2);
                }
                first.style
            })
            .collect()
    }

    fn sample_texts() -> Vec<&'static str> {
        vec![
            "",
            "hello world this is a fairly long ascii sentence with many words",
            "tight-no-spaces-0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "   leading and trailing spaces   ",
            "a\tb\tc tabbed text",
            "line with\r\nCRLF inside it",
            "combining e\u{301} and n\u{303} marks",
            "你好 世界 CJK mixed with ascii",
            "emoji 😀 party 🎉 time",
        ]
    }

    #[test]
    fn ascii_fast_path_row_starts_matches_old_path_across_classes_and_widths() {
        for text in sample_texts() {
            for width in 1u16..=200 {
                assert_eq!(
                    row_starts(text, width),
                    old_row_starts(text, width),
                    "text={text:?} width={width}"
                );
            }
        }
    }

    #[test]
    fn ascii_fast_path_styles_matches_old_path_across_classes_and_widths() {
        let red = Style::new().fg(ratatui::style::Color::Red);
        for text in sample_texts() {
            let mid = text
                .char_indices()
                .nth(text.chars().count() / 2)
                .map(|(i, _)| i)
                .unwrap_or(0);
            let (head, tail) = text.split_at(mid);
            let line = Line::from(vec![
                Span::styled(head.to_string(), red),
                Span::raw(tail.to_string()),
            ]);
            assert_eq!(
                styles(text, &line),
                old_styles(text, &line),
                "text={text:?}"
            );
        }
    }
}
