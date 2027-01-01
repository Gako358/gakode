use gakode_highlight::{code_spans, unified_line};
use gakode_tui::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::markdown::Paint;
use crate::transcript::{LineKind, TLine};

pub(crate) fn styled_line(line: &TLine, theme: &Theme) -> Line<'static> {
    let color = match line.kind {
        LineKind::UserHeader => theme.light_blue,
        LineKind::User => theme.white,
        LineKind::Assistant => theme.fg,
        LineKind::ToolFold | LineKind::ToolBody => theme.muted,
        LineKind::Notice => theme.yellow,
        LineKind::Divider => theme.blue,
    };
    let mut base = Style::default().fg(color);
    if line.kind == LineKind::UserHeader {
        base = base.add_modifier(Modifier::BOLD);
    }
    match &line.paint {
        Paint::Plain => Line::from(Span::styled(line.text.clone(), base)),
        Paint::Code { start, line: code } => match line.text.get(*start..) {
            Some(rest) => {
                let mut spans = Vec::new();
                if *start > 0 {
                    spans.push(Span::styled(line.text[..*start].to_string(), base));
                }
                spans.extend(code_spans(rest, Some(code), base, theme));
                Line::from(spans)
            }
            None => Line::from(Span::styled(line.text.clone(), base)),
        },
        Paint::Marks(marks) => {
            let mut spans = Vec::new();
            let mut pos = 0usize;
            let mut valid = true;
            for (r, mark) in marks {
                let (Some(gap), Some(piece)) =
                    (line.text.get(pos..r.start), line.text.get(r.start..r.end))
                else {
                    valid = false;
                    break;
                };
                if !gap.is_empty() {
                    spans.push(Span::styled(gap.to_string(), base));
                }
                let style = base.fg(mark.role.color(theme)).add_modifier(mark.modifier);
                spans.push(Span::styled(piece.to_string(), style));
                pos = r.end;
            }
            match (valid, line.text.get(pos..)) {
                (true, Some(rest)) => {
                    if !rest.is_empty() {
                        spans.push(Span::styled(rest.to_string(), base));
                    }
                    Line::from(spans)
                }
                _ => Line::from(Span::styled(line.text.clone(), base)),
            }
        }
        Paint::Diff(row) => {
            let raw = line.text.strip_prefix("  ").unwrap_or(&line.text);
            unified_line("  ", raw, row, theme)
        }
    }
}

#[cfg(test)]
mod tests {
    use gakode_highlight::{Mark, ProseRole};

    use super::*;

    fn plain_tline(text: &str, paint: Paint) -> TLine {
        TLine {
            text: text.to_string(),
            fold: None,
            path: None,
            agent_chat: None,
            message_start: true,
            kind: LineKind::Assistant,
            image: None,
            paint,
        }
    }

    #[test]
    fn highlight_chat_invalid_mark_range_falls_back_to_plain() {
        let theme = Theme::default();
        let line = plain_tline(
            "hi",
            Paint::Marks(vec![(10..12, Mark::new(ProseRole::Path))]),
        );
        let styled = styled_line(&line, &theme);
        assert_eq!(styled.spans.len(), 1);
        assert_eq!(styled.spans[0].content.as_ref(), "hi");
    }

    #[test]
    fn highlight_chat_a_quoted_string_a_path_and_inline_code_get_different_colours() {
        let theme = Theme::default();
        let text = "see \"quoted\" and src/main.rs and `code` now";
        let marks = vec![
            (4..12, Mark::new(ProseRole::QuotedString)),
            (17..28, Mark::new(ProseRole::Path)),
            (33..39, Mark::new(ProseRole::InlineCode)),
        ];
        let line = plain_tline(text, Paint::Marks(marks));
        let styled = styled_line(&line, &theme);
        let mut colors = std::collections::HashSet::new();
        for span in &styled.spans {
            colors.insert(span.style.fg);
        }
        assert!(
            colors.len() >= 4,
            "expected at least 4 distinct colours (plain + 3 marks), got {colors:?}"
        );
    }
}
