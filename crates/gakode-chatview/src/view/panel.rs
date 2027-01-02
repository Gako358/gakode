//! The approval and question panel, shown directly under the transcript.
//!
//! An approval or question is not folded into its tool block, so `y`, `Y` and `n` can work
//! from anywhere in the chat: what they decide must stay on screen. The label and choice
//! lines are always shown in full; only the body below them may be cut, with a note saying
//! how much was left out.
//!
//! Every line this module hands back is already exactly one screen row, no wider than the
//! pane: the caller draws them one row each, with no further wrapping of its own. An agent
//! picks the label and the command text, so nothing here may assume either is short, has no
//! huge run of blanks, or has no embedded line breaks.

use std::ops::Range;

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use gakode_contracts::{
    AttentionBody, AttentionItem, ClientRequest, Decision, Overview, QuestionOption, ToolCall,
    ToolDisplay, own_tool,
};
use gakode_core::{AttentionId, CallId, Key, KeyCode};
use gakode_tui::{Action, Cx, Handled, RenderCx, Theme, Then};
use gakode_vim::graphemes;
use serde_json::Value;

use crate::attention::{AttentionState, QuestionState};
use crate::keys::no_ctrl_alt_logo;
use crate::paint::{self, Tone};
use crate::transcript::{self, FoldId, TLine};
use crate::wrap;

use super::ChatView;

#[derive(Default)]
pub(super) struct Panel {
    state: AttentionState,
    state_for: Option<AttentionId>,
    /// The approval's built body, so a highlighted diff is parsed once per item, not once
    /// per frame: `transcript::call_body`'s diff highlighting keeps weak references that a
    /// fresh parse every render cannot reuse, so the painted colours are lost after the
    /// first frame unless the same built `Vec<TLine>` survives across renders of the same
    /// item.
    body: Vec<TLine>,
}

pub(super) struct PanelView {
    pub lines: Vec<Line<'static>>,
    pub focus: usize,
    pub rows: u16,
}

/// Header (1) and the prompt's own minimum (3): the rows `view.rs::chat_layout` always takes
/// before the panel sees any of its own request. One constant so the panel's hard ceiling and
/// its own body budget can never drift apart from each other or from `chat_layout`.
const LAYOUT_RESERVED: u16 = 4;

fn rows_to_u16(rows: usize) -> u16 {
    u16::try_from(rows).unwrap_or(u16::MAX)
}

fn text_cells(text: &str) -> usize {
    graphemes(text).map(wrap::cell_width).sum()
}

/// The style each grapheme of `text` has in `line`, assuming `line`'s styled graphemes
/// correspond 1:1 to `text`'s own (true for every `Line` this module builds from `text`).
fn row_styles(text: &str, line: &Line) -> Vec<Style> {
    wrap::styles(text, line)
}

/// Splits `text` into the rows it occupies at `width`, each trimmed so it is never wider
/// than the pane: `wrap::row_starts` lets a row of trailing blanks overflow `width`
/// harmlessly, but text after a long run of blanks must still be counted as its own row,
/// not swallowed by one nothing can actually display.
fn split_rows<'a>(text: &'a str, styles: &[Style], width: u16) -> Vec<(Vec<&'a str>, Vec<Style>)> {
    let symbols: Vec<&str> = graphemes(text).collect();
    let starts = wrap::row_starts(text, width);
    starts
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = starts.get(i + 1).copied().unwrap_or(symbols.len());
            trim_row(&symbols[start..end], &styles[start..end], width)
        })
        .collect()
}

fn trim_row<'a>(symbols: &[&'a str], styles: &[Style], width: u16) -> (Vec<&'a str>, Vec<Style>) {
    let mut used = 0usize;
    let mut n = 0;
    for symbol in symbols {
        let cells = wrap::cell_width(symbol);
        if used + cells > usize::from(width) {
            break;
        }
        used += cells;
        n += 1;
    }
    (symbols[..n].to_vec(), styles[..n].to_vec())
}

/// `wrap::cell_width` counts a tab as 4 cells, but ratatui (and the terminal under it) gives
/// a raw tab byte one cell and its own tab stop, which can move real text off screen with no
/// sign of it. Writing it as that many literal spaces keeps what is drawn in lockstep with
/// what was counted.
fn row_line(symbols: &[&str], styles: &[Style]) -> Line<'static> {
    let mut spans = Vec::new();
    let mut current = String::new();
    let mut current_style = Style::default();
    for (i, (&symbol, &style)) in symbols.iter().zip(styles).enumerate() {
        if i > 0 && style != current_style && !current.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut current), current_style));
        }
        current_style = style;
        if symbol == "\t" {
            current.push_str(&" ".repeat(wrap::cell_width(symbol)));
        } else {
            current.push_str(symbol);
        }
    }
    if !current.is_empty() {
        spans.push(Span::styled(current, current_style));
    }
    Line::from(spans)
}

/// Rows `text` occupies at `width` with one uniform style, for plain text (reasons, the
/// pending-count note, "Cancel") that has no structured per-character styling of its own.
fn uniform_rows(text: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    let styles = vec![style; graphemes(text).count()];
    split_rows(text, &styles, width)
        .into_iter()
        .map(|(symbols, styles)| row_line(&symbols, &styles))
        .collect()
}

/// Rows `text` occupies at `width`, keeping the per-character styling `styled` already gave
/// it (`styled`'s own text must be `text`, rendered with no wrapping of its own yet).
fn styled_rows(text: &str, styled: &Line<'static>, width: u16) -> Vec<Line<'static>> {
    let styles = row_styles(text, styled);
    split_rows(text, &styles, width)
        .into_iter()
        .map(|(symbols, styles)| row_line(&symbols, &styles))
        .collect()
}

/// `styled`'s rows cut to at most `limit` of them (at least one), with a marker appended to
/// the last kept row if it does not fit: the cut always lands on a real row boundary, since
/// it works on the same row list every other row in the panel is built from.
/// `finish` runs on the raw, already-cut rows, told whether the cut dropped any rows, so a
/// caller merging something else onto the last row can decide its whole trailing marker in
/// one step (see `question_rows_with`, which this mirrors).
fn cut_styled_row_parts_with<'a>(
    text: &'a str,
    styled: &Line<'static>,
    limit: usize,
    width: u16,
    finish: impl FnOnce(&mut Vec<(Vec<&'a str>, Vec<Style>)>, bool),
) -> Vec<(Vec<&'a str>, Vec<Style>)> {
    let styles = row_styles(text, styled);
    let mut rows = split_rows(text, &styles, width);
    let truncated = rows.len() > limit;
    rows.truncate(limit.max(1));
    finish(&mut rows, truncated);
    rows
}

fn cut_styled_row_parts<'a>(
    text: &'a str,
    styled: &Line<'static>,
    limit: usize,
    width: u16,
    muted: Style,
) -> Vec<(Vec<&'a str>, Vec<Style>)> {
    cut_styled_row_parts_with(text, styled, limit, width, |rows, truncated| {
        if truncated && let Some(last) = rows.last_mut() {
            append_ellipsis(last, width, muted);
        }
    })
}

fn cut_styled_rows(
    text: &str,
    styled: &Line<'static>,
    limit: usize,
    width: u16,
    muted: Style,
) -> Vec<Line<'static>> {
    parts_to_lines(cut_styled_row_parts(text, styled, limit, width, muted))
}

/// `text` split into its source lines; an empty string is still one (empty) line, so a caller
/// never has to special-case "nothing to show" versus "one blank line".
fn source_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        vec![""]
    } else {
        text.lines().collect()
    }
}

/// Body rows beyond this share of the pane, and never more than the pane has left once the
/// head (pending note, label, choices) is accounted for, are cut, so the cut notice itself
/// always survives too.
fn body_budget(height: u16, head_rows: usize) -> usize {
    let by_share = usize::from(height) * 2 / 3;
    let by_room = usize::from(height.saturating_sub(LAYOUT_RESERVED)).saturating_sub(head_rows);
    by_share.min(by_room)
}

/// Must match `gakode-gateway/src/remember.rs`: only `shell_command` and `git` are remembered
/// by their exact command, every other own tool is remembered by name alone.
fn remember_line(tool: &str) -> String {
    let bare = own_tool(tool).unwrap_or(tool);
    if matches!(bare, "shell_command" | "git") {
        "Accept and remember this exact command (Y)".to_string()
    } else {
        format!(
            "Accept and allow every {} call in this chat (Y)",
            transcript::visible(bare)
        )
    }
}

fn choice_rows(text: String, tone: Tone, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    uniform_rows(&text, tone.style(theme), width)
}

/// The one line with both of the keys that can still undo a bad approval, for when not
/// even the full choice list fits: never cut, only shortened to a less descriptive wording
/// (still carrying both keys) or appended to. Ordered most to least descriptive; the
/// shortest (3 chars) always fits, so a fitting entry always exists.
const COMPACT_FORMS: &[(&str, Range<usize>, Range<usize>)] = &[
    ("Accept (y) Reject (n)", 7..10, 18..21),
    ("Accept(y) Reject(n)", 6..9, 16..19),
    ("y accept n reject", 0..1, 9..10),
    ("y/n", 0..1, 2..3),
];

/// Splices a red `…` onto the end of `row`, trimming its own content from the end as needed
/// but never past `protect` graphemes (the row's own key text). Returns `false`, leaving
/// `row` untouched, when that is not enough, so the caller can fall back to a shorter key
/// form with more width to spare.
fn try_append_cut_marker(
    row: &mut (Vec<&str>, Vec<Style>),
    width: u16,
    style: Style,
    protect: usize,
) -> bool {
    let marker_cells = text_cells("…");
    let budget = usize::from(width).saturating_sub(marker_cells);
    let mut used: usize = row.0.iter().map(|s| wrap::cell_width(s)).sum();
    let mut keep = row.0.len();
    while used > budget {
        if keep <= protect {
            return false;
        }
        keep -= 1;
        used -= wrap::cell_width(row.0[keep]);
    }
    row.0.truncate(keep);
    row.1.truncate(keep);
    row.0.push("…");
    row.1.push(style);
    true
}

/// The rows of the most descriptive `COMPACT_FORMS` entry that fits within `ceiling` and,
/// when `hidden > 0`, still finds room for the red cut marker - on its own row, or spliced
/// onto the key line without trimming either key - so a narrower pane gets a shorter
/// wording rather than losing a key or the fact of the cut.
fn compact_rows(width: u16, theme: &Theme, ceiling: usize, hidden: usize) -> Vec<Line<'static>> {
    let red = Style::default().fg(theme.red);
    let mut shortest_fit: Option<Vec<(Vec<&str>, Vec<Style>)>> = None;
    for entry in COMPACT_FORMS {
        let text = entry.0;
        let y_range = entry.1.clone();
        let n_range = entry.2.clone();
        let tones = [(y_range, Tone::Accept), (n_range.clone(), Tone::Reject)];
        let styled = paint::toned(text, &tones, Style::default(), theme);
        let starts = wrap::row_starts(text, width);
        let styles = row_styles(text, &styled);
        let rows = split_rows(text, &styles, width);
        if rows.len() > ceiling {
            continue;
        }
        if hidden == 0 {
            return parts_to_lines(rows);
        }
        if rows.len() < ceiling {
            let mut lines = parts_to_lines(rows);
            let room = ceiling - lines.len();
            lines.extend(notice_rows_fit(hidden, width, theme, room));
            return lines;
        }
        let mut rows = rows;
        let last_start = starts.last().copied().unwrap_or(0);
        let protect = if n_range.start >= last_start {
            n_range.end - last_start
        } else {
            0
        };
        if let Some(last) = rows.last_mut()
            && try_append_cut_marker(last, width, red, protect)
        {
            return parts_to_lines(rows);
        }
        shortest_fit = Some(rows);
    }
    parts_to_lines(shortest_fit.unwrap_or_default())
}

fn parts_to_lines(parts: Vec<(Vec<&str>, Vec<Style>)>) -> Vec<Line<'static>> {
    parts
        .into_iter()
        .map(|(symbols, styles)| row_line(&symbols, &styles))
        .collect()
}

/// `styled_line` colours a body line's text but not its indent; the indent span is given
/// column 0's own background (read off `styled_line`'s own first span) so `extend_tint`,
/// which only extends a background already present there, still continues a diff's tint
/// through the indent.
fn indented_line(line: &TLine, theme: &Theme) -> Line<'static> {
    let indent = " ".repeat(line.indent as usize);
    let styled = paint::styled_line(line, theme);
    if indent.is_empty() {
        return styled;
    }
    let indent_style = match styled.spans.first().and_then(|span| span.style.bg) {
        Some(bg) => Style::default().bg(bg),
        None => Style::default(),
    };
    let mut spans = vec![Span::styled(indent, indent_style)];
    spans.extend(styled.spans);
    Line::from(spans)
}

fn indented_body_rows(line: &TLine, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let indent = " ".repeat(line.indent as usize);
    let text = format!("{indent}{}", line.text);
    let full = indented_line(line, theme);
    styled_rows(&text, &full, width)
}

/// One row per source line of the reason, never more than one row's worth of total cells
/// treated as one giant row: a hook or hand-typed reason can contain its own line breaks.
fn reason_rows(reason: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let visible_reason = transcript::visible(reason);
    let style = Style::default().fg(theme.comment);
    source_lines(&visible_reason)
        .into_iter()
        .flat_map(|line| uniform_rows(&format!("   {line}"), style, width))
        .collect()
}

/// The question text's rows: one per source line (`wrap::row_starts` treats `\n` as an
/// ordinary control character, not a break, so each source line is wrapped separately), cut
/// to at most `limit` rows. `finish` runs on the raw, already-cut rows while they are still
/// a plain `&str`, not yet `'static`, and is told whether the cut actually dropped any rows,
/// so a caller merging something else onto the last row (e.g. Cancel) can decide the row's
/// whole trailing marker in one step instead of appending to what `finish` already wrote.
fn question_rows_with(
    question: &str,
    limit: usize,
    width: u16,
    theme: &Theme,
    finish: impl FnOnce(&mut Vec<(Vec<&str>, Vec<Style>)>, bool),
) -> Vec<Line<'static>> {
    let visible_question = transcript::visible(question);
    let style = Tone::Question.style(theme);
    let source_texts: Vec<String> = source_lines(&visible_question)
        .into_iter()
        .enumerate()
        .map(|(i, source)| {
            if i == 0 {
                format!("Q: {source}")
            } else {
                source.to_string()
            }
        })
        .collect();
    let mut rows: Vec<(Vec<&str>, Vec<Style>)> = Vec::new();
    for text in &source_texts {
        let styles = vec![style; graphemes(text).count()];
        rows.extend(split_rows(text, &styles, width));
    }
    let truncated = rows.len() > limit;
    rows.truncate(limit.max(1));
    finish(&mut rows, truncated);
    parts_to_lines(rows)
}

fn question_rows(question: &str, limit: usize, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    question_rows_with(question, limit, width, theme, |rows, truncated| {
        if truncated && let Some(last) = rows.last_mut() {
            append_ellipsis(last, width, Style::default().fg(theme.muted));
        }
    })
}

/// The label's rows, cut to at most `limit` of them (at least one) with `…` on the last kept
/// row if it does not fit: an agent can choose an arbitrarily long label, but the choice
/// lines below it must never be pushed off screen by it.
fn label_rows(
    label: &str,
    tones: &[(Range<usize>, Tone)],
    limit: usize,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let base = Style::default().fg(theme.function);
    let styled = paint::toned(label, tones, base, theme);
    cut_styled_rows(
        label,
        &styled,
        limit,
        width,
        Style::default().fg(theme.muted),
    )
}

fn append_marker(
    row: &mut (Vec<&str>, Vec<Style>),
    width: u16,
    marker: &'static str,
    style: Style,
) {
    let marker_cells = text_cells(marker);
    let budget = usize::from(width).saturating_sub(marker_cells);
    let mut used: usize = row.0.iter().map(|s| wrap::cell_width(s)).sum();
    while used > budget {
        let Some(removed) = row.0.pop() else { break };
        row.1.pop();
        used -= wrap::cell_width(removed);
    }
    for symbol in graphemes(marker) {
        row.0.push(symbol);
        row.1.push(style);
    }
}

fn append_ellipsis(row: &mut (Vec<&str>, Vec<Style>), width: u16, muted: Style) {
    append_marker(row, width, "…", muted);
}

/// Appends `" Cancel"` or `" ESC"` to `row`. When `hidden` is already true (something else,
/// not `row`'s own text, is cut), or when `row`'s own text does not fit beside either key
/// form without trimming, reserves room for a `…` together with the key in one step, so
/// trimming for one can never erase the other. Otherwise prefers whichever key form shows
/// `row`'s text in full: `" Cancel"`, then the shorter `" ESC"`, before ever cutting.
fn append_cancel_or_esc_after_cut(
    row: &mut (Vec<&str>, Vec<Style>),
    width: u16,
    hidden: bool,
    cut_style: Style,
    cancel_style: Style,
) {
    let used: usize = row.0.iter().map(|s| wrap::cell_width(s)).sum();
    if !hidden {
        for marker in [" Cancel", " ESC"] {
            if used + text_cells(marker) <= usize::from(width) {
                append_marker(row, width, marker, cancel_style);
                return;
            }
        }
    }
    let ellipsis_cells = text_cells("…");
    let full = " Cancel";
    let marker = if ellipsis_cells + text_cells(full) <= usize::from(width) {
        full
    } else {
        " ESC"
    };
    let budget = usize::from(width).saturating_sub(ellipsis_cells + text_cells(marker));
    let mut used = used;
    while used > budget {
        let Some(removed) = row.0.pop() else { break };
        row.1.pop();
        used -= wrap::cell_width(removed);
    }
    row.0.push("…");
    row.1.push(cut_style);
    for symbol in graphemes(marker) {
        row.0.push(symbol);
        row.1.push(cancel_style);
    }
}

fn notice_text(hidden: usize) -> (String, String) {
    (
        format!("… {hidden} more rows, open the tool call to read all"),
        format!("… {hidden} more rows"),
    )
}

fn options_notice_text(hidden: usize) -> (String, String) {
    (
        format!("… {hidden} more options, j/k to move"),
        format!("… {hidden} more options"),
    )
}

/// Tries the full wording first, falls back to the short one, and as a last resort truncates
/// that if `room` still is not enough: a narrow-and-short pane can run out of space for the
/// explanation, but the one fact the security boundary depends on - that something is cut -
/// must still fit somewhere, not be silently dropped.
fn fit_notice(
    full: &str,
    short: &str,
    style: Style,
    width: u16,
    room: usize,
) -> Vec<Line<'static>> {
    let full_rows = uniform_rows(full, style, width);
    if full_rows.len() <= room {
        return full_rows;
    }
    let short_rows = uniform_rows(short, style, width);
    if short_rows.len() <= room {
        return short_rows;
    }
    let mut rows = short_rows;
    rows.truncate(room.max(1));
    rows
}

fn notice_rows(hidden: usize, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let (full, _) = notice_text(hidden);
    uniform_rows(&full, Style::default().fg(theme.red), width)
}

fn notice_rows_fit(hidden: usize, width: u16, theme: &Theme, room: usize) -> Vec<Line<'static>> {
    let (full, short) = notice_text(hidden);
    fit_notice(&full, &short, Style::default().fg(theme.red), width, room)
}

fn options_notice_rows(hidden: usize, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let (full, _) = options_notice_text(hidden);
    uniform_rows(&full, Style::default().fg(theme.comment), width)
}

fn options_notice_rows_fit(
    hidden: usize,
    width: u16,
    theme: &Theme,
    room: usize,
) -> Vec<Line<'static>> {
    let (full, short) = options_notice_text(hidden);
    fit_notice(
        &full,
        &short,
        Style::default().fg(theme.comment),
        width,
        room,
    )
}

/// Appends the hidden-options count, or just `…` if even that does not fit, to the end of
/// `line` - never by trimming anything `line` already holds, so Cancel (or ESC, or the
/// option text a caller merged onto it) is never the thing sacrificed to make room.
fn append_options_notice_or_ellipsis(
    line: &mut Line<'static>,
    width: u16,
    theme: &Theme,
    hidden: usize,
) {
    let used: usize = line
        .spans
        .iter()
        .map(|span| text_cells(&span.content))
        .sum();
    let style = Style::default().fg(theme.comment);
    let (full, short) = options_notice_text(hidden);
    for marker in [format!("  {full}"), format!("  {short}"), "  …".to_string()] {
        if used + text_cells(&marker) <= usize::from(width) {
            line.spans.push(Span::styled(marker, style));
            return;
        }
    }
}

fn option_line(
    option: &QuestionOption,
    multiple: bool,
    selected: bool,
    checked: bool,
    theme: &Theme,
) -> (Line<'static>, String) {
    let marker = if selected { "> " } else { "  " };
    let checkbox = match (multiple, checked) {
        (false, _) => "",
        (true, true) => "[x] ",
        (true, false) => "[ ] ",
    };
    let mut label_style = Tone::Option.style(theme);
    let mut desc_style = Style::default().fg(theme.comment);
    if selected {
        label_style = label_style.bg(theme.gray);
        desc_style = desc_style.bg(theme.gray);
    }
    let label_text = format!("{marker}{checkbox}{}", transcript::visible(&option.label));
    let mut plain = label_text.clone();
    let mut spans = vec![Span::styled(label_text, label_style)];
    if let Some(description) = &option.description {
        let desc = format!("  {}", transcript::visible(description));
        plain.push_str(&desc);
        spans.push(Span::styled(desc, desc_style));
    }
    (Line::from(spans), plain)
}

#[allow(clippy::too_many_arguments)]
fn approval_panel(
    call_id: &CallId,
    tool: &str,
    args: &Value,
    preview: Option<&ToolDisplay>,
    reason: Option<&str>,
    pending: usize,
    body: &[TLine],
    area: Rect,
    theme: &Theme,
) -> (Vec<Line<'static>>, usize) {
    let call = ToolCall {
        id: call_id.clone(),
        provider_id: String::new(),
        name: tool.to_string(),
        args: args.clone(),
    };
    let (label, tones) = transcript::call_label(&call, None, preview);
    let label = format!("{label} 🚧");

    let pending_lines = if pending > 1 {
        uniform_rows(
            &format!("(1 of {pending} pending)"),
            Style::default().fg(theme.comment),
            area.width,
        )
    } else {
        Vec::new()
    };

    let mut choices: Vec<Vec<Line<'static>>> = vec![
        choice_rows("   Accept (y)".into(), Tone::Accept, area.width, theme),
        choice_rows(
            format!("   {}", remember_line(tool)),
            Tone::Accept,
            area.width,
            theme,
        ),
    ];
    if pending > 1 {
        choices.push(choice_rows(
            format!("   Accept all {pending} waiting (A)"),
            Tone::Accept,
            area.width,
            theme,
        ));
    }
    choices.push(choice_rows(
        "   Reject (n)".into(),
        Tone::Reject,
        area.width,
        theme,
    ));
    choices.push(choice_rows(
        "   Reject and tell the agent what to do differently (N)".into(),
        Tone::Reject,
        area.width,
        theme,
    ));

    let choice_row_count: usize = choices.iter().map(Vec::len).sum();
    let ceiling = usize::from(area.height.saturating_sub(LAYOUT_RESERVED));

    // Built up front, so the compact layout below can still say how much it is hiding rather
    // than dropping it silently.
    let mut cut_candidates: Vec<Line<'static>> = Vec::new();
    if let Some(reason) = reason {
        cut_candidates.extend(reason_rows(reason, area.width, theme));
    }
    for line in body {
        cut_candidates.extend(indented_body_rows(line, area.width, theme));
    }

    // Reserved against the worst case (everything below the choices is cut) so the label can
    // never leave the notice itself with no room: `notice_rows` is sized from the total, an
    // upper bound on however many rows actually end up hidden.
    let notice_reserve = if cut_candidates.is_empty() {
        0
    } else {
        notice_rows(cut_candidates.len(), area.width, theme).len()
    };
    let mandatory = pending_lines.len() + choice_row_count + notice_reserve;

    if mandatory >= ceiling {
        let hidden =
            label_rows(&label, &tones, usize::MAX, area.width, theme).len() + cut_candidates.len();
        return (compact_rows(area.width, theme, ceiling, hidden), 0);
    }

    let mut lines = pending_lines;
    lines.extend(label_rows(
        &label,
        &tones,
        ceiling - mandatory,
        area.width,
        theme,
    ));
    for choice in choices {
        lines.extend(choice);
    }

    let head_rows = lines.len();
    let budget = body_budget(area.height, head_rows);
    let total = cut_candidates.len();
    if total <= budget {
        lines.extend(cut_candidates);
    } else {
        // Sized against `total` (an upper bound on the real hidden count, which can only be
        // smaller) so the notice's own row count is never under-reserved.
        let reserve = notice_rows(total, area.width, theme).len();
        let usable = budget.saturating_sub(reserve).min(total);
        lines.extend(cut_candidates.drain(..usable));
        let hidden = total - usable;
        let room = ceiling.saturating_sub(lines.len()).max(1);
        lines.extend(notice_rows_fit(hidden, area.width, theme, room));
    }
    (lines, 0)
}

impl ChatView {
    /// An attention item belongs here either directly, or because this is the root chat of
    /// the sub-agent chat it was raised in: approvals and questions always surface in the
    /// root chat, never only inside a sub-agent's own view.
    fn matches_panel_chat(&self, item: &AttentionItem) -> bool {
        item.chat == self.chat || item.root_chat == self.chat
    }

    fn current_attention<'o>(&self, overview: &'o Overview) -> Option<&'o AttentionItem> {
        overview
            .attention
            .iter()
            .filter(|item| self.matches_panel_chat(item))
            .min_by_key(|item| item.at)
    }

    /// The current item, synced into `Panel`'s state; or, when none is pending, a state reset
    /// so a leftover free-text draft cannot keep capturing keys or keep `answer()` non-empty
    /// once its question is gone (answered elsewhere, or the turn stopped).
    fn synced_attention(&mut self, overview: &Overview) -> Option<AttentionItem> {
        match self.current_attention(overview).cloned() {
            Some(item) => {
                self.sync_panel_state(&item);
                Some(item)
            }
            None => {
                if self.panel.state_for.take().is_some() {
                    self.panel.state.reset();
                    self.panel.body = Vec::new();
                }
                None
            }
        }
    }

    fn pending_attention_count(&self, overview: &Overview) -> usize {
        overview
            .attention
            .iter()
            .filter(|item| self.matches_panel_chat(item))
            .count()
    }

    /// Resets to match a newly-shown item; a free-text-only question (no options) starts
    /// directly in `Freeform`, since there is nothing to select from. An approval's body is
    /// built here too, once per item rather than once per frame.
    fn sync_panel_state(&mut self, item: &AttentionItem) {
        if self.panel.state_for.as_ref() == Some(&item.id) {
            return;
        }
        self.panel.state_for = Some(item.id.clone());
        match &item.body {
            AttentionBody::Question {
                options,
                allow_freeform,
                ..
            } if options.is_empty() && *allow_freeform => {
                self.panel.state.question = QuestionState::Freeform {
                    text: String::new(),
                };
                self.panel.body = Vec::new();
            }
            AttentionBody::Question { .. } => {
                self.panel.state.reset();
                self.panel.body = Vec::new();
            }
            AttentionBody::Approval {
                tool,
                args,
                preview,
                ..
            } => {
                self.panel.state.reset();
                let call = ToolCall {
                    id: item.call.clone(),
                    provider_id: String::new(),
                    name: tool.clone(),
                    args: args.clone(),
                };
                self.panel.body = transcript::call_body(&call, None, preview.as_ref(), 3);
            }
        }
    }

    fn decide(&mut self, cx: &mut Cx, id: &AttentionId, decision: Decision) {
        cx.request(ClientRequest::Decide {
            id: id.clone(),
            decision,
        });
    }

    fn approve_all(&mut self, cx: &mut Cx) {
        let ids: Vec<AttentionId> = cx
            .overview()
            .attention
            .iter()
            .filter(|item| {
                self.matches_panel_chat(item) && matches!(item.body, AttentionBody::Approval { .. })
            })
            .map(|item| item.id.clone())
            .collect();
        for id in ids {
            self.decide(cx, &id, Decision::Allow);
        }
    }

    fn decide_first(&mut self, cx: &mut Cx, decision: Decision) {
        if let Some(id) = self
            .current_attention(cx.overview())
            .map(|item| item.id.clone())
        {
            self.decide(cx, &id, decision);
        }
    }

    /// Asks for a reason through the same floating prompt other commands use, then sends it
    /// on as the denial's reason so it still reaches the model.
    fn reject_with_reason(&mut self, cx: &mut Cx, id: AttentionId) {
        cx.act(Action::Prompt {
            label: "Reject and tell the agent what to do differently".into(),
            initial: String::new(),
            run: Box::new(move |reason| {
                vec![Action::Request {
                    req: ClientRequest::Decide {
                        id,
                        decision: Decision::Deny {
                            reason: Some(reason),
                        },
                    },
                    then: Then::Nothing,
                }]
            }),
        });
    }

    pub(super) fn panel_command(&mut self, id: &str, cx: &mut Cx) -> bool {
        match id {
            "chat.approve-all" => self.approve_all(cx),
            "chat.approve-and-remember" => self.decide_first(cx, Decision::AllowAndRemember),
            "chat.reject-next" => self.decide_first(cx, Decision::Deny { reason: None }),
            _ => return false,
        }
        true
    }

    /// The free text being typed for a question that has no options or was switched into
    /// free text, shown in the prompt row after `Answer>` instead of in the panel itself.
    pub(super) fn answer(&self) -> Option<&str> {
        match &self.panel.state.question {
            QuestionState::Freeform { text } => Some(text.as_str()),
            QuestionState::Options { .. } => None,
        }
    }

    pub(super) fn has_free_text_question(&self, overview: &Overview) -> bool {
        self.current_attention(overview).is_some_and(|item| {
            matches!(
                item.body,
                AttentionBody::Question {
                    allow_freeform: true,
                    ..
                }
            )
        })
    }

    pub(super) fn waits_for_approval(&self, line: &TLine, overview: &Overview) -> bool {
        if let Some(FoldId::Call(call)) = &line.fold
            && overview.attention.iter().any(|item| &item.call == call)
        {
            return true;
        }
        match &line.agent_chat {
            Some(chat) => overview.attention.iter().any(|item| &item.chat == chat),
            None => false,
        }
    }

    pub(super) fn panel_paste(&mut self, text: &str, cx: &Cx) -> bool {
        let Some(item) = self.synced_attention(cx.overview()) else {
            return false;
        };
        if !matches!(item.body, AttentionBody::Question { .. }) {
            return false;
        }
        match &mut self.panel.state.question {
            QuestionState::Freeform { text: answer } => {
                answer.push_str(text);
                true
            }
            QuestionState::Options { .. } => false,
        }
    }

    pub(super) fn panel_key(&mut self, key: &Key, cx: &mut Cx) -> Option<Handled> {
        let item = self.synced_attention(cx.overview())?;
        match &item.body {
            AttentionBody::Approval { .. } if no_ctrl_alt_logo(&key.mods) => match &key.code {
                KeyCode::Char('y') => {
                    self.decide(cx, &item.id, Decision::Allow);
                    Some(Handled::Yes)
                }
                KeyCode::Char('Y') => {
                    self.decide(cx, &item.id, Decision::AllowAndRemember);
                    Some(Handled::Yes)
                }
                KeyCode::Char('A') => {
                    self.approve_all(cx);
                    Some(Handled::Yes)
                }
                KeyCode::Char('n') | KeyCode::Char('d') => {
                    self.decide(cx, &item.id, Decision::Deny { reason: None });
                    Some(Handled::Yes)
                }
                KeyCode::Char('N') => {
                    self.reject_with_reason(cx, item.id.clone());
                    Some(Handled::Yes)
                }
                _ => None,
            },
            AttentionBody::Question {
                options,
                allow_freeform,
                multiple,
                ..
            } => self.handle_question_key(&item.id, options, *allow_freeform, *multiple, key, cx),
            _ => None,
        }
    }

    fn handle_question_key(
        &mut self,
        id: &AttentionId,
        options: &[QuestionOption],
        allow_freeform: bool,
        multiple: bool,
        key: &Key,
        cx: &mut Cx,
    ) -> Option<Handled> {
        let cancel = |this: &mut Self, cx: &mut Cx| {
            this.decide(
                cx,
                id,
                Decision::Deny {
                    reason: Some("The user cancelled the question".into()),
                },
            );
        };
        match &mut self.panel.state.question {
            QuestionState::Freeform { text } => match key.code {
                KeyCode::Char(c) if no_ctrl_alt_logo(&key.mods) => {
                    text.push(c);
                    Some(Handled::Yes)
                }
                KeyCode::Backspace => {
                    text.pop();
                    Some(Handled::Yes)
                }
                KeyCode::Esc if options.is_empty() => {
                    cancel(self, cx);
                    Some(Handled::Yes)
                }
                KeyCode::Esc => {
                    self.panel.state.question = QuestionState::Options { selected: 0 };
                    Some(Handled::Yes)
                }
                KeyCode::Enter => {
                    let text = std::mem::take(text);
                    let mut parts = self.panel.state.checked_labels(options);
                    if !text.is_empty() || parts.is_empty() {
                        parts.push(text);
                    }
                    let answer = parts.join("\n");
                    self.panel.state.reset();
                    self.decide(cx, id, Decision::Answer { text: answer });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            QuestionState::Options { selected } if no_ctrl_alt_logo(&key.mods) => match &key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(options.len().saturating_sub(1));
                    Some(Handled::Yes)
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    Some(Handled::Yes)
                }
                KeyCode::Tab if multiple && !options.is_empty() => {
                    let checked = &mut self.panel.state.checked;
                    if !checked.remove(selected) {
                        checked.insert(*selected);
                    }
                    Some(Handled::Yes)
                }
                KeyCode::Char('/') | KeyCode::Char('i') if allow_freeform => {
                    self.panel.state.question = QuestionState::Freeform {
                        text: String::new(),
                    };
                    Some(Handled::Yes)
                }
                KeyCode::Esc => {
                    cancel(self, cx);
                    Some(Handled::Yes)
                }
                KeyCode::Enter if !options.is_empty() => {
                    let selected = *selected;
                    let checked = self.panel.state.checked_labels(options);
                    let answer = if checked.is_empty() {
                        options
                            .get(selected)
                            .map(|o| o.label.clone())
                            .unwrap_or_default()
                    } else {
                        checked.join("\n")
                    };
                    self.panel.state.reset();
                    self.decide(cx, id, Decision::Answer { text: answer });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            QuestionState::Options { .. } => None,
        }
    }

    pub(super) fn panel_view(&mut self, area: Rect, cx: &RenderCx) -> Option<PanelView> {
        let item = self.synced_attention(cx.overview)?;
        let pending = self.pending_attention_count(cx.overview);
        let theme = cx.theme;
        let (lines, focus) = match &item.body {
            AttentionBody::Approval {
                tool,
                args,
                preview,
                reason,
            } => approval_panel(
                &item.call,
                tool,
                args,
                preview.as_ref(),
                reason.as_deref(),
                pending,
                &self.panel.body,
                area,
                theme,
            ),
            AttentionBody::Question {
                question,
                options,
                multiple,
                ..
            } => self.question_panel(
                question,
                options,
                *multiple,
                pending,
                area.width,
                area.height,
                theme,
            ),
        };
        let rows = rows_to_u16(lines.len());
        Some(PanelView { lines, focus, rows })
    }

    #[allow(clippy::too_many_arguments)]
    fn question_panel(
        &self,
        question: &str,
        options: &[QuestionOption],
        multiple: bool,
        pending: usize,
        width: u16,
        height: u16,
        theme: &Theme,
    ) -> (Vec<Line<'static>>, usize) {
        let pending_lines = if pending > 1 {
            uniform_rows(
                &format!("(1 of {pending} pending)"),
                Style::default().fg(theme.comment),
                width,
            )
        } else {
            Vec::new()
        };
        let cancel_rows = uniform_rows("Cancel", Tone::Reject.style(theme), width);
        let ceiling = usize::from(height.saturating_sub(LAYOUT_RESERVED));

        if options.is_empty() {
            let mandatory = pending_lines.len() + cancel_rows.len();
            if mandatory < ceiling {
                let mut lines = pending_lines;
                lines.extend(question_rows(question, ceiling - mandatory, width, theme));
                lines.extend(cancel_rows);
                return (lines, 0);
            }
            // Not enough room for the pending note and Cancel together: the note is
            // dropped first, and Cancel (or ESC) is merged onto the question's own cut row
            // when even Cancel's own row does not fit by itself.
            let cancel_style = Tone::Reject.style(theme);
            let muted = Style::default().fg(theme.muted);
            if ceiling <= cancel_rows.len() {
                let finish = |rows: &mut Vec<(Vec<&str>, Vec<Style>)>, truncated: bool| {
                    if let Some(last) = rows.last_mut() {
                        append_cancel_or_esc_after_cut(last, width, truncated, muted, cancel_style);
                    }
                };
                let lines = question_rows_with(question, ceiling.max(1), width, theme, finish);
                return (lines, 0);
            }
            let after_cancel = ceiling - cancel_rows.len();
            let mut lines = question_rows(question, after_cancel, width, theme);
            lines.extend(cancel_rows);
            return (lines, 0);
        }

        let selected_index = match &self.panel.state.question {
            QuestionState::Options { selected } => Some(*selected),
            QuestionState::Freeform { .. } => None,
        };
        let anchor = selected_index
            .unwrap_or(0)
            .min(options.len().saturating_sub(1));

        let checked = &self.panel.state.checked;
        let option_parts: Vec<(Line<'static>, String)> = options
            .iter()
            .enumerate()
            .map(|(i, option)| {
                option_line(
                    option,
                    multiple,
                    selected_index == Some(i),
                    checked.contains(&i),
                    theme,
                )
            })
            .collect();
        let option_rows: Vec<Vec<Line<'static>>> = option_parts
            .iter()
            .map(|(styled, plain)| styled_rows(plain, styled, width))
            .collect();
        let anchor_len = option_rows[anchor].len();

        let options_reserve = if options.len() > 1 {
            options_notice_rows(options.len() - 1, width, theme).len()
        } else {
            0
        };
        let mandatory = pending_lines.len() + cancel_rows.len() + options_reserve;

        if mandatory + anchor_len >= ceiling {
            // Not even the selected option and Cancel comfortably fit: Cancel is reserved
            // first (never silently dropped by the option's own cut), and whatever room
            // that leaves for the question and the option is allocated after it.
            let (styled, plain) = &option_parts[anchor];
            let muted = Style::default().fg(theme.muted);
            let cancel_style = Tone::Reject.style(theme);

            if ceiling <= cancel_rows.len() {
                // Not even Cancel's own row fits by itself: merge it onto the selected
                // option's own (cut) row(s), which is all the room there is. The question
                // is never shown in this branch, so it is always hidden too.
                let finish = |rows: &mut Vec<(Vec<&str>, Vec<Style>)>, _truncated: bool| {
                    if let Some(last) = rows.last_mut() {
                        append_cancel_or_esc_after_cut(last, width, true, muted, cancel_style);
                    }
                };
                let parts = cut_styled_row_parts_with(plain, styled, ceiling.max(1), width, finish);
                return (parts_to_lines(parts), 0);
            }

            let after_cancel = ceiling - cancel_rows.len();
            // Even here, part of the question stays visible once there is a pane of three
            // rows or more to work with, by cutting the selected option's own text (with
            // its own `…`) instead of dropping the question outright.
            let question_floor = if ceiling >= 3 {
                after_cancel.saturating_sub(1).min(1)
            } else {
                0
            };
            let anchor_budget = after_cancel - question_floor;

            let mut lines = Vec::new();
            if question_floor > 0 {
                lines.extend(question_rows(question, question_floor, width, theme));
            }
            lines.extend(cut_styled_rows(plain, styled, anchor_budget, width, muted));

            let hidden = options.len() - 1;
            let mut cancel_rows = cancel_rows;
            if hidden > 0 {
                let room = ceiling.saturating_sub(lines.len() + cancel_rows.len());
                if room > 0 {
                    lines.extend(options_notice_rows_fit(hidden, width, theme, room));
                } else if let Some(last) = cancel_rows.last_mut() {
                    append_options_notice_or_ellipsis(last, width, theme, hidden);
                }
            }
            lines.extend(cancel_rows);
            return (lines, 0);
        }

        let available_for_rest = ceiling - mandatory - anchor_len;
        let question_lines = question_rows(question, available_for_rest.max(1), width, theme);
        let remaining_for_options = available_for_rest.saturating_sub(question_lines.len());

        let mut lo = anchor;
        let mut hi = anchor + 1;
        let mut used = 0usize;
        loop {
            let mut expanded = false;
            if hi < options.len() && used + option_rows[hi].len() <= remaining_for_options {
                used += option_rows[hi].len();
                hi += 1;
                expanded = true;
            } else if lo > 0 && used + option_rows[lo - 1].len() <= remaining_for_options {
                lo -= 1;
                used += option_rows[lo].len();
                expanded = true;
            }
            if !expanded {
                break;
            }
        }
        let hidden = options.len() - (hi - lo);

        let mut lines = pending_lines;
        lines.extend(question_lines);
        let mut focus = 0;
        for (i, rows) in option_rows.into_iter().enumerate().take(hi).skip(lo) {
            if i == anchor {
                focus = lines.len();
            }
            lines.extend(rows);
        }
        if hidden > 0 {
            let room = ceiling.saturating_sub(lines.len() + cancel_rows.len());
            if room > 0 {
                lines.extend(options_notice_rows_fit(hidden, width, theme, room));
            }
        }
        lines.extend(cancel_rows);
        (lines, focus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_core::{ChatId, ProjectId};
    use gakode_tui::Theme;

    fn diff_item(chat: &ChatId) -> AttentionItem {
        AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from("p-test"),
            chat: chat.clone(),
            root_chat: chat.clone(),
            agent: "lead".into(),
            call: CallId::new(),
            at: 1,
            body: AttentionBody::Approval {
                tool: "edit_file".into(),
                args: serde_json::json!({"path": "a.rs"}),
                preview: Some(ToolDisplay::Diff {
                    path: "a.rs".into(),
                    unified: "+line\n".into(),
                }),
                reason: None,
            },
        }
    }

    #[test]
    fn two_renders_reuse_the_same_body() {
        let chat = ChatId::from("c-cache");
        let mut view = ChatView::new(chat.clone());
        let item = diff_item(&chat);
        let overview = Overview {
            attention: vec![item],
            ..Default::default()
        };
        let theme = Theme::default();
        let area = Rect::new(0, 0, 80, 20);
        let cx = RenderCx {
            theme: &theme,
            focused: true,
            overview: &overview,
            now: 0,
        };
        view.panel_view(area, &cx);
        let first_ptr = view.panel.body.as_ptr();
        view.panel_view(area, &cx);
        let second_ptr = view.panel.body.as_ptr();
        assert_eq!(
            first_ptr, second_ptr,
            "the body must not be rebuilt on a second render of the same item"
        );
    }

    /// A cut that lands exactly on a source line's own last row must still say so: three
    /// one-row lines cut to two rows leaves the third entirely unlisted, which a
    /// remaining-budget-per-line count can silently reach zero on without ever visiting the
    /// `else` branch that adds the marker.
    #[test]
    fn question_rows_marks_a_cut_that_lands_exactly_on_a_source_line_boundary() {
        let theme = Theme::default();
        let rows = question_rows("line one\nline two\nline three", 2, 40, &theme);
        assert_eq!(rows.len(), 2, "must still respect the limit");
        let last_text: String = rows
            .last()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .unwrap_or_default();
        assert!(
            last_text.contains('…'),
            "the cut must be marked even though it fell on a line boundary: {last_text:?}"
        );
    }

    fn base_item(chat: &ChatId, body: AttentionBody) -> AttentionItem {
        AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from("p-test"),
            chat: chat.clone(),
            root_chat: chat.clone(),
            agent: "lead".into(),
            call: CallId::new(),
            at: 1,
            body,
        }
    }

    fn numbered_options(n: usize, desc_len: usize) -> Vec<QuestionOption> {
        (0..n)
            .map(|i| QuestionOption {
                label: format!("OPT{i:03}"),
                description: if desc_len > 0 {
                    Some("d".repeat(desc_len))
                } else {
                    None
                },
            })
            .collect()
    }

    fn approval_grid_items(chat: &ChatId) -> Vec<(&'static str, Vec<AttentionItem>)> {
        let no_body = AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        };
        vec![
            ("short", vec![base_item(chat, no_body.clone())]),
            (
                "long_label",
                vec![base_item(
                    chat,
                    AttentionBody::Approval {
                        tool: "edit_file".into(),
                        args: serde_json::json!({"path": "x".repeat(200)}),
                        preview: None,
                        reason: None,
                    },
                )],
            ),
            (
                "long_body",
                vec![base_item(
                    chat,
                    AttentionBody::Approval {
                        tool: "edit_file".into(),
                        args: serde_json::json!({"path": "a.rs"}),
                        preview: Some(ToolDisplay::Diff {
                            path: "a.rs".into(),
                            unified: (0..200).map(|i| format!("+line {i}\n")).collect(),
                        }),
                        reason: None,
                    },
                )],
            ),
            (
                "long_reason",
                vec![base_item(
                    chat,
                    AttentionBody::Approval {
                        tool: "edit_file".into(),
                        args: serde_json::json!({"path": "a.rs"}),
                        preview: None,
                        reason: Some("r".repeat(2000)),
                    },
                )],
            ),
            (
                "several_pending",
                (0..4).map(|_| base_item(chat, no_body.clone())).collect(),
            ),
        ]
    }

    fn question_grid_items(chat: &ChatId) -> Vec<(&'static str, Vec<AttentionItem>, Vec<usize>)> {
        let thirty_lines: String = (0..30)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let filler = || {
            base_item(
                chat,
                AttentionBody::Approval {
                    tool: "edit_file".into(),
                    args: serde_json::json!({}),
                    preview: None,
                    reason: None,
                },
            )
        };
        let no_options_item = AttentionItem {
            at: 0,
            ..base_item(
                chat,
                AttentionBody::Question {
                    question: "Pick a name?".into(),
                    options: Vec::new(),
                    allow_freeform: true,
                    multiple: false,
                },
            )
        };
        vec![
            (
                "one_option",
                vec![base_item(
                    chat,
                    AttentionBody::Question {
                        question: "Pick one?".into(),
                        options: numbered_options(1, 0),
                        allow_freeform: true,
                        multiple: false,
                    },
                )],
                vec![0],
            ),
            (
                "two_options",
                vec![base_item(
                    chat,
                    AttentionBody::Question {
                        question: "Pick one?".into(),
                        options: numbered_options(2, 0),
                        allow_freeform: true,
                        multiple: false,
                    },
                )],
                vec![0, 1],
            ),
            (
                "forty_options",
                vec![base_item(
                    chat,
                    AttentionBody::Question {
                        question: "Pick one?".into(),
                        options: numbered_options(40, 0),
                        allow_freeform: true,
                        multiple: false,
                    },
                )],
                vec![0, 20, 39],
            ),
            (
                "long_description",
                vec![base_item(
                    chat,
                    AttentionBody::Question {
                        question: "Pick one?".into(),
                        options: numbered_options(5, 650),
                        allow_freeform: true,
                        multiple: false,
                    },
                )],
                vec![0, 2, 4],
            ),
            (
                "thirty_line_question",
                vec![base_item(
                    chat,
                    AttentionBody::Question {
                        question: thirty_lines,
                        options: numbered_options(3, 0),
                        allow_freeform: true,
                        multiple: false,
                    },
                )],
                vec![0, 1, 2],
            ),
            ("no_options_alone", vec![no_options_item.clone()], vec![0]),
            (
                "no_options_several_pending",
                vec![no_options_item, filler(), filler(), filler()],
                vec![0],
            ),
        ]
    }

    /// `panel_view` must never hand back more rows than the caller has room for, whatever
    /// the pane size or content. Stepped rather than exhaustive to keep this fast, over the
    /// same grid the behavioural tests in `tests/panel.rs` sweep through the real `ChatView`.
    #[test]
    fn lines_never_exceed_the_ceiling_across_the_size_and_content_grid() {
        let theme = Theme::default();
        let chat = ChatId::from("c-ceiling-grid");
        let widths = [16u16, 20, 26, 33, 40, 50, 60, 80, 120];
        let heights = [5u16, 6, 7, 8, 10, 13, 17, 22, 30];
        let approvals = approval_grid_items(&chat);
        let questions = question_grid_items(&chat);

        for &width in &widths {
            for &height in &heights {
                let ceiling = usize::from(height.saturating_sub(LAYOUT_RESERVED));
                let area = Rect::new(0, 0, width, height);

                for (name, items) in &approvals {
                    let mut view = ChatView::new(chat.clone());
                    let overview = Overview {
                        attention: items.clone(),
                        ..Default::default()
                    };
                    let cx = RenderCx {
                        theme: &theme,
                        focused: true,
                        overview: &overview,
                        now: 0,
                    };
                    if let Some(panel) = view.panel_view(area, &cx) {
                        assert!(
                            panel.lines.len() <= ceiling,
                            "{name} approval at {width}x{height}: {} lines > ceiling {ceiling}",
                            panel.lines.len()
                        );
                    }
                }

                for (name, items, positions) in &questions {
                    for &selected in positions {
                        let mut view = ChatView::new(chat.clone());
                        let overview = Overview {
                            attention: items.clone(),
                            ..Default::default()
                        };
                        let cx = RenderCx {
                            theme: &theme,
                            focused: true,
                            overview: &overview,
                            now: 0,
                        };
                        view.panel_view(area, &cx);
                        view.panel.state.question = QuestionState::Options { selected };
                        if let Some(panel) = view.panel_view(area, &cx) {
                            assert!(
                                panel.lines.len() <= ceiling,
                                "{name} question selected={selected} at {width}x{height}: {} \
                                 lines > ceiling {ceiling}",
                                panel.lines.len()
                            );
                        }
                    }
                }
            }
        }
    }
}
