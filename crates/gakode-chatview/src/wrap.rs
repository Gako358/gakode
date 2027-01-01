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

/// The grapheme index each row of `text` starts at once wrapped to `width` cells. Breaks after
/// blanks where it can; blanks that do not fit stay at the end of their row.
pub fn row_starts(text: &str, width: u16) -> Vec<usize> {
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

/// The style `line` gives each grapheme of `text`, the text it was built from; `line` may have
/// its tabs expanded to spaces.
pub fn styles(text: &str, line: &Line) -> Vec<Style> {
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
}
