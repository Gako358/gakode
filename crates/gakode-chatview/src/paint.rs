use std::ops::Range;

use gakode_highlight::{code_spans, unified_line};
use gakode_tui::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::markdown::Paint;
use crate::transcript::{LineKind, TLine};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Key,
    Value,
    File,
    Added,
    Removed,
    Command,
    Approved,
    Question,
    Option,
    Accept,
    Reject,
    Hint,
}

impl Tone {
    pub(crate) fn style(self, theme: &Theme) -> Style {
        match self {
            Tone::Key | Tone::Hint => Style::default().fg(theme.comment),
            Tone::Value => Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            Tone::File => Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
            Tone::Added => Style::default()
                .fg(theme.green)
                .add_modifier(Modifier::BOLD),
            Tone::Removed => Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
            Tone::Command => Style::default()
                .fg(theme.yellow)
                .add_modifier(Modifier::BOLD),
            Tone::Approved => Style::default()
                .fg(theme.green)
                .add_modifier(Modifier::BOLD),
            Tone::Question => Style::default()
                .fg(theme.green)
                .add_modifier(Modifier::BOLD),
            Tone::Option => Style::default()
                .fg(theme.function)
                .add_modifier(Modifier::UNDERLINED),
            Tone::Accept => Style::default()
                .fg(theme.green)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            Tone::Reject => Style::default()
                .fg(theme.red)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        }
    }
}

fn line_color(kind: LineKind, theme: &Theme) -> Style {
    let color = match kind {
        LineKind::User | LineKind::Assistant | LineKind::ToolBody => theme.fg,
        LineKind::ToolFold => theme.function,
        LineKind::AgentFold => theme.light_blue,
        LineKind::ThoughtFold => theme.comment,
        LineKind::Notice | LineKind::Divider => theme.light_blue,
    };
    let mut base = Style::default().fg(color);
    if kind == LineKind::User {
        base = base.add_modifier(Modifier::BOLD);
    }
    base
}

pub(crate) fn toned(
    text: &str,
    tones: &[(Range<usize>, Tone)],
    base: Style,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut valid = true;
    for (range, tone) in tones {
        let (Some(gap), Some(piece)) = (text.get(pos..range.start), text.get(range.clone())) else {
            valid = false;
            break;
        };
        if !gap.is_empty() {
            spans.push(Span::styled(gap.to_string(), base));
        }
        if !piece.is_empty() {
            spans.push(Span::styled(piece.to_string(), tone.style(theme)));
        }
        pos = range.end;
    }
    match (valid, text.get(pos..)) {
        (true, Some(rest)) => {
            if !rest.is_empty() {
                spans.push(Span::styled(rest.to_string(), base));
            }
            Line::from(spans)
        }
        _ => Line::from(Span::styled(text.to_string(), base)),
    }
}

pub(crate) fn styled_line(line: &TLine, theme: &Theme) -> Line<'static> {
    let base = line_color(line.kind, theme);

    if !line.tones.is_empty() {
        return toned(&line.text, &line.tones, base, theme);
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
        Paint::Diff(row) => unified_line("", &line.text, row, theme),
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
            status: None,
            level: 0,
            indent: 0,
            tones: Vec::new(),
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
    fn highlight_chat_a_heading_a_link_and_inline_code_get_different_colours() {
        // quoted_string, path, prose_number, command, strong and emphasis fall back to `fg`,
        // so this picks the roles that still carry their own colour by default.
        let theme = Theme::default();
        let text = "see Title and http://a and `code` now";
        let marks = vec![
            (4..9, Mark::new(ProseRole::Heading)),
            (14..22, Mark::new(ProseRole::Link)),
            (28..32, Mark::new(ProseRole::InlineCode)),
        ];
        let line = plain_tline(text, Paint::Marks(marks));
        let styled = styled_line(&line, &theme);
        let mut colors = std::collections::HashSet::new();
        for span in &styled.spans {
            colors.insert(span.style.fg);
        }
        assert!(
            colors.len() >= 3,
            "expected at least 3 distinct colours (plain + heading/link + inline code), got {colors:?}"
        );
    }

    #[test]
    fn a_nested_diff_is_tinted_to_the_edge() {
        let theme = Theme::default();
        let mut line = plain_tline(
            "+added",
            Paint::Diff(gakode_highlight::unified_rows("a.rs", &["+added".to_string()])[0].clone()),
        );
        line.indent = 6;
        line.level = 2;
        let styled = styled_line(&line, &theme);
        // `extend_tint` (gakode-highlight) only carries a row's background to the pane edge
        // when its own last column already has the diff tint; a span that stops short of it
        // would leave the rest of the row unpainted.
        let last = styled.spans.last().expect("at least one span");
        assert_eq!(last.style.bg, Some(theme.diff_added_bg));
    }

    #[test]
    fn each_element_has_its_colour() {
        let theme = Theme::default();
        assert_eq!(Tone::Key.style(&theme).fg, Some(theme.comment));
        assert_eq!(Tone::Value.style(&theme).fg, Some(theme.fg));
        assert!(
            Tone::Value
                .style(&theme)
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(Tone::File.style(&theme).fg, Some(theme.blue));
        assert_eq!(Tone::Added.style(&theme).fg, Some(theme.green));
        assert_eq!(Tone::Removed.style(&theme).fg, Some(theme.red));
        assert_eq!(Tone::Command.style(&theme).fg, Some(theme.yellow));
        assert_eq!(Tone::Approved.style(&theme).fg, Some(theme.green));
        assert_eq!(Tone::Question.style(&theme).fg, Some(theme.green));
        assert_eq!(Tone::Option.style(&theme).fg, Some(theme.function));
        assert_eq!(Tone::Accept.style(&theme).fg, Some(theme.green));
        assert_eq!(Tone::Reject.style(&theme).fg, Some(theme.red));
        assert_eq!(Tone::Hint.style(&theme).fg, Some(theme.comment));

        let mut line = plain_tline("fix it", Paint::Plain);
        line.kind = LineKind::User;
        let styled = styled_line(&line, &theme);
        assert_eq!(styled.spans[0].style.fg, Some(theme.fg));
        assert!(styled.spans[0].style.add_modifier.contains(Modifier::BOLD));

        let mut tool = plain_tline("⏵ Reading a.rs", Paint::Plain);
        tool.kind = LineKind::ToolFold;
        assert_eq!(
            styled_line(&tool, &theme).spans[0].style.fg,
            Some(theme.function)
        );

        let mut agent = plain_tline("⏵ explorer", Paint::Plain);
        agent.kind = LineKind::AgentFold;
        assert_eq!(
            styled_line(&agent, &theme).spans[0].style.fg,
            Some(theme.light_blue)
        );

        // System lines (stop, errors, notices, compaction) share one colour.
        let mut notice = plain_tline("Turn interrupted", Paint::Plain);
        notice.kind = LineKind::Notice;
        assert_eq!(
            styled_line(&notice, &theme).spans[0].style.fg,
            Some(theme.light_blue)
        );
        let mut divider = plain_tline("--- compacted: summary ---", Paint::Plain);
        divider.kind = LineKind::Divider;
        assert_eq!(
            styled_line(&divider, &theme).spans[0].style.fg,
            Some(theme.light_blue)
        );
    }
}
