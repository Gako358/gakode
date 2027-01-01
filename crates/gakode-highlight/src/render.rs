use gakode_git::LineKind;
use gakode_tui::Theme;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};

use crate::diff::UnifiedRow;
use crate::service::CodeLine;
use crate::syntax::Class;

fn expand_tabs(text: &str) -> String {
    text.replace('\t', "    ")
}

fn class_color(class: Class, theme: &Theme) -> ratatui::style::Color {
    match class {
        Class::Comment => theme.comment,
        Class::Keyword => theme.keyword,
        Class::Operator => theme.operator,
        Class::String => theme.string,
        Class::Constant => theme.constant,
        Class::Function => theme.function,
        Class::Type => theme.type_,
        Class::Tag => theme.tag,
        Class::Attribute => theme.attribute,
        Class::Number => theme.number,
        Class::Escape => theme.escape,
        Class::Regexp => theme.regexp,
        Class::Annotation => theme.annotation,
        Class::Inserted => theme.green,
        Class::Deleted => theme.red,
    }
}

pub fn code_spans(
    text: &str,
    code: Option<&CodeLine>,
    base: Style,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let runs = code.map(|c| c.runs()).filter(|r| !r.is_empty());
    let Some(runs) = runs else {
        return vec![Span::styled(expand_tabs(text), base)];
    };

    let mut spans = Vec::with_capacity(runs.len() * 2 + 1);
    let mut pos = 0usize;
    for run in runs.iter() {
        if run.start < pos || run.end > text.len() || run.start >= run.end {
            continue;
        }
        if run.start > pos
            && let Some(gap) = text.get(pos..run.start)
        {
            spans.push(Span::styled(expand_tabs(gap), base));
        }
        if let Some(piece) = text.get(run.start..run.end) {
            spans.push(Span::styled(
                expand_tabs(piece),
                base.fg(class_color(run.class, theme)),
            ));
            pos = run.end;
        }
    }
    if pos < text.len()
        && let Some(rest) = text.get(pos..)
    {
        spans.push(Span::styled(expand_tabs(rest), base));
    }
    if spans.is_empty() {
        spans.push(Span::styled(expand_tabs(text), base));
    }
    spans
}

pub fn diff_line(
    prefix: &str,
    kind: LineKind,
    text: &str,
    code: Option<&CodeLine>,
    theme: &Theme,
) -> Line<'static> {
    match kind {
        LineKind::NoNewline => {
            let muted = Style::default().fg(theme.muted);
            Line::from(vec![
                Span::styled(prefix.to_string(), muted),
                Span::styled(expand_tabs(text), muted),
            ])
        }
        LineKind::Context => {
            let base = Style::default().fg(theme.fg);
            let mut spans = vec![
                Span::styled(prefix.to_string(), base),
                Span::styled(" ", base),
            ];
            spans.extend(code_spans(text, code, base, theme));
            Line::from(spans)
        }
        LineKind::Added | LineKind::Removed => {
            let (tint, sign, sign_color) = if kind == LineKind::Added {
                (theme.diff_added_bg, "+", theme.green)
            } else {
                (theme.diff_removed_bg, "-", theme.red)
            };
            let base = Style::default().fg(theme.fg).bg(tint);
            let mut spans = vec![
                Span::styled(prefix.to_string(), base),
                Span::styled(sign, Style::default().fg(sign_color).bg(tint)),
            ];
            spans.extend(code_spans(text, code, base, theme));
            Line::from(spans)
        }
    }
}

pub fn unified_line(prefix: &str, raw: &str, row: &UnifiedRow, theme: &Theme) -> Line<'static> {
    match row.kind {
        None => {
            let base = Style::default().fg(theme.fg);
            Line::from(vec![
                Span::styled(prefix.to_string(), base),
                Span::styled(expand_tabs(raw), base),
            ])
        }
        Some(kind) => {
            let text = strip_sign(kind, raw);
            diff_line(prefix, kind, text, row.code.as_ref(), theme)
        }
    }
}

fn strip_sign(kind: LineKind, raw: &str) -> &str {
    match kind {
        LineKind::Added => raw.strip_prefix('+').unwrap_or(raw),
        LineKind::Removed => raw.strip_prefix('-').unwrap_or(raw),
        LineKind::NoNewline => raw,
        LineKind::Context => raw.strip_prefix(' ').unwrap_or(raw),
    }
}

pub fn extend_tint(area: Rect, buf: &mut Buffer, theme: &Theme) {
    for row in 0..area.height {
        let y = area.y + row;
        let Some(tint) = buf
            .cell((area.x, y))
            .map(|c| c.bg)
            .filter(|bg| *bg == theme.diff_added_bg || *bg == theme.diff_removed_bg)
        else {
            continue;
        };
        for col in 0..area.width {
            if let Some(cell) = buf.cell_mut((area.x + col, y)) {
                cell.bg = tint;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::widgets::{Paragraph, Widget, Wrap};

    fn spans_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn highlight_diff_context_line_has_space_sign_and_no_tint() {
        let theme = gakode_tui::Theme::default();
        let line = diff_line("  ", LineKind::Context, "fn main() {}", None, &theme);
        assert_eq!(spans_text(&line), "   fn main() {}");
        assert!(line.spans.iter().all(|s| s.style.bg.is_none()));
    }

    #[test]
    fn highlight_diff_added_line_tints_every_span_including_prefix() {
        let theme = gakode_tui::Theme::default();
        let line = diff_line("  ", LineKind::Added, "fn main() {}", None, &theme);
        assert_eq!(spans_text(&line), "  +fn main() {}");
        assert!(
            line.spans
                .iter()
                .all(|s| s.style.bg == Some(theme.diff_added_bg))
        );
        assert_eq!(line.spans[1].style.fg, Some(theme.green));
    }

    #[test]
    fn highlight_diff_removed_line_uses_red_sign_and_tint() {
        let theme = gakode_tui::Theme::default();
        let line = diff_line("  ", LineKind::Removed, "fn main() {}", None, &theme);
        assert!(
            line.spans
                .iter()
                .all(|s| s.style.bg == Some(theme.diff_removed_bg))
        );
        assert_eq!(line.spans[1].style.fg, Some(theme.red));
    }

    #[test]
    fn highlight_diff_no_newline_has_no_sign_and_no_tint() {
        let theme = gakode_tui::Theme::default();
        let line = diff_line(
            "  ",
            LineKind::NoNewline,
            "No newline at end of file",
            None,
            &theme,
        );
        assert_eq!(spans_text(&line), "  No newline at end of file");
        assert!(line.spans.iter().all(|s| s.style.bg.is_none()));
    }

    #[test]
    fn highlight_diff_unified_line_no_newline_keeps_the_backslash() {
        let theme = gakode_tui::Theme::default();
        let row = UnifiedRow {
            kind: Some(LineKind::NoNewline),
            code: None,
        };
        let raw = "\\ No newline at end of file";
        let line = unified_line("  ", raw, &row, &theme);
        assert_eq!(spans_text(&line), format!("  {raw}"));
        assert!(
            line.spans
                .iter()
                .all(|s| s.style.fg == Some(theme.muted) && s.style.bg.is_none())
        );
    }

    #[test]
    fn highlight_diff_tabs_expand_to_four_spaces() {
        let theme = gakode_tui::Theme::default();
        let line = diff_line("  ", LineKind::Context, "a\tb", None, &theme);
        assert_eq!(spans_text(&line), "   a    b");
    }

    #[test]
    fn highlight_diff_wrapped_row_tints_to_last_column() {
        let theme = gakode_tui::Theme::default();
        let text = "x".repeat(22);
        let line = diff_line("  ", LineKind::Added, &text, None, &theme);
        let area = Rect::new(0, 0, 10, 3);
        let mut buf = Buffer::empty(area);
        Widget::render(
            Paragraph::new(line).wrap(Wrap { trim: false }),
            area,
            &mut buf,
        );
        extend_tint(area, &mut buf, &theme);
        for row in 0..area.height {
            let cell = buf
                .cell((area.x + area.width - 1, area.y + row))
                .expect("cell exists");
            assert_eq!(
                cell.bg, theme.diff_added_bg,
                "row {row} must be tinted to the last column"
            );
        }
    }

    #[test]
    fn highlight_diff_extend_tint_leaves_untinted_rows_alone() {
        let theme = gakode_tui::Theme::default();
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        extend_tint(area, &mut buf, &theme);
        for col in 0..area.width {
            let cell = buf.cell((col, 0)).expect("cell exists");
            assert_ne!(cell.bg, theme.diff_added_bg);
            assert_ne!(cell.bg, theme.diff_removed_bg);
        }
    }
}
