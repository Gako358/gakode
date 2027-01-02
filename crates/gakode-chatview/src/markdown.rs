use std::iter::Peekable;
use std::ops::Range;

use gakode_highlight::{Code, CodeLine, Mark, ProseRole, UnifiedRow, code, prose_marks};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, OffsetIter, Options, Parser, Tag, TagEnd};
use ratatui::text::Span;

use crate::slash;
use crate::transcript::visible_prose;

type Events<'a> = Peekable<OffsetIter<'a>>;

/// Indentation, in source characters, divided by this many per nesting level (floored), then
/// taken modulo `UNORDERED_MARKERS.len()` to pick the bullet for that depth.
const UNORDERED_MARKERS: [char; 7] = ['●', '◎', '○', '◆', '◇', '►', '•'];

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Paint {
    #[default]
    Plain,
    /// `start` is the byte offset where the code starts in the line (a fenced block may share
    /// its first line with a preceding list item marker).
    Code { start: usize, line: CodeLine },
    /// Byte ranges and roles, local to the line: `gakode_highlight::prose_marks`'s output. A
    /// line with no marks uses `Plain` instead.
    Marks(Vec<(Range<usize>, Mark)>),
    /// Set directly on a line's `text` (the raw diff line, no added prefix); `markdown.rs`
    /// never produces this variant itself.
    Diff(UnifiedRow),
}

pub(crate) struct FlatLine {
    pub text: String,
    pub paint: Paint,
}

struct Block {
    /// One entry per physical line the block occupies in `out`, index-for-index with
    /// `code`'s `CodeLine`s, excluding any quote marker or list marker that precedes it on
    /// its own line (the highlighter only ever sees clean code text).
    lines: Vec<Range<usize>>,
    code: Option<Code>,
}

/// One fenced or indented code block's own line ranges (see `Block::lines`) plus its fence
/// info string. A block's lines are not always one contiguous span in `out`: a quote's or a
/// list's own marker, repeated on every line, sits between them.
type FencedRanges = Vec<(Vec<Range<usize>>, String)>;
type Structure = Vec<(Range<usize>, Mark)>;

/// Flushes the run from `*run_start` to `out_len` under the current top-of-stack mark (if
/// any), exactly like `classify` in `gakode-highlight/src/syntax.rs` flushes a run of its scope
/// stack, then moves `*run_start` to `out_len` regardless, so the next run starts there.
fn flush_run(out_len: usize, stack: &[Mark], run_start: &mut usize, structure: &mut Structure) {
    if let Some(&top) = stack.last()
        && out_len > *run_start
    {
        structure.push((*run_start..out_len, top));
    }
    *run_start = out_len;
}

/// Records a one-shot mark for text that does not wrap further nested content (inline code,
/// a list item marker), combined with whatever is currently on the stack.
fn push_leaf(start: usize, end: usize, role: ProseRole, stack: &[Mark], structure: &mut Structure) {
    structure.push((start..end, Mark::new(role).inside(stack.last().copied())));
}

/// Blank (whitespace-only) lines in `clean` immediately before the line `next_start` starts
/// on, found by scanning the raw source backward line by line from there, stopping at the
/// first non-blank one. This is independent of exactly how much of a blank-line gap a
/// preceding construct's own event range happens to absorb (a list's range reaches through
/// its trailing blank lines; a paragraph's or a rule's reaches through only its own line
/// ending; a code block's reaches through neither), since it never looks at that range at
/// all; scanning backward (rather than collecting every line from the start of the document)
/// also keeps one call cheap regardless of how far into a long reply it lands.
fn blank_lines_before(clean: &str, next_start: usize) -> usize {
    let mut pos = clean[..next_start].rfind('\n').map_or(0, |i| i + 1);
    let mut count = 0;
    while pos > 0 {
        let line_end = pos - 1;
        let line_start = clean[..line_end].rfind('\n').map_or(0, |i| i + 1);
        if !clean[line_start..line_end].trim().is_empty() {
            break;
        }
        count += 1;
        pos = line_start;
    }
    count
}

/// Separates `out` from the block about to start at `next_start`, reproducing the source's
/// blank-line count. If `out` does not yet end with a newline, one more is added first for
/// the plain line break every block boundary needs; if it already does (e.g. a preceding code
/// or table block's own content, or an earlier call already having added the blank lines),
/// only the extra blank-line newlines are added, so the two never double up.
fn separate(out: &mut String, clean: &str, next_start: usize) {
    if out.is_empty() {
        return;
    }
    let blanks = blank_lines_before(clean, next_start);
    let needed = if out.ends_with('\n') {
        blanks
    } else {
        blanks + 1
    };
    for _ in 0..needed {
        out.push('\n');
    }
}

/// Ensures `out` ends with a newline, for a transition where the source's blank-line count
/// does not apply (e.g. a list item's own end, which is not itself the start of anything at
/// a known source position).
fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push_quote_marker(out: &mut String, depth: u32) {
    for _ in 0..depth {
        out.push('▌');
    }
    out.push(' ');
}

/// Writes the source's blank-line gap before a block starting at `range_start`, unless
/// `opened` (this is the event right after a quote's own opening, or after a list item's
/// marker, either of which already wrote it), then reports whether `out` is now at the start
/// of a fresh line - before this event's own handler pushes any indentation or marker text of
/// its own, since either would turn the trailing newline this checks for into a trailing
/// space. Shared by every `Start(Tag::_)` arm that can open a quote's first line or follow
/// another block inside one, so every kind of block gets the source's blank lines and its
/// `▌` marker(s) the same way, rather than a separate decision per block.
fn open_block(out: &mut String, clean: &str, range_start: usize, opened: bool) -> bool {
    if !opened {
        separate(out, clean, range_start);
    }
    out.is_empty() || out.ends_with('\n')
}

/// Prefixes every physical line of `text` (a block, such as a table, that renders several of
/// its own lines at once) with `depth` quote markers, shifting `structure`'s ranges to match;
/// the first line is only prefixed when `mark_first` (it may instead continue a marker's own
/// line, e.g. a list bullet, the same as any other block). `structure`'s ranges are assumed
/// not to cross a `\n`, true of everything `render_table` produces (no cell holds one).
fn quote_every_line(
    text: &str,
    structure: Structure,
    depth: u32,
    mark_first: bool,
) -> (String, Structure) {
    if depth == 0 {
        return (text.to_string(), structure);
    }
    let mut marker = String::new();
    push_quote_marker(&mut marker, depth);
    let mut out =
        String::with_capacity(text.len() + marker.len() * (text.matches('\n').count() + 1));
    let mut shifted: Structure = Vec::with_capacity(structure.len());
    let mut idx = 0usize;
    let mut old_pos = 0usize;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if i > 0 || mark_first {
            out.push_str(&marker);
        }
        let line_start_old = old_pos;
        let line_start_new = out.len();
        out.push_str(line);
        let line_end_old = line_start_old + line.len();
        while idx < structure.len() && structure[idx].0.start < line_end_old {
            let (r, mark) = &structure[idx];
            let new_start = line_start_new + (r.start - line_start_old);
            let new_end = line_start_new + (r.end - line_start_old);
            shifted.push((new_start..new_end, *mark));
            idx += 1;
        }
        old_pos = line_end_old + 1;
    }
    (out, shifted)
}

/// The number of leading space characters on `pos`'s physical source line: the literal,
/// un-normalised indentation a human reading the source would see. `pulldown_cmark`'s own
/// item offset backs out any indentation beyond a list's required continuation width, which
/// would misclassify a consistently (e.g. 4-space) indented nested list under this formula,
/// so this re-reads the raw line instead of trusting that offset's column.
fn source_indent(clean: &str, pos: usize) -> usize {
    let line_start = clean[..pos].rfind('\n').map_or(0, |i| i + 1);
    clean[line_start..]
        .chars()
        .take_while(|&c| c == ' ')
        .count()
}

type TableCell = (String, Structure);
type TableRow = Vec<TableCell>;

/// Drains the rest of a table's events (header, body rows and the closing tag) from an
/// offset iterator already positioned right after `Event::Start(Tag::Table(_))`. Stops on
/// `End(Table)` or, for a table left unfinished at the end of the reply, on running out of
/// events, rather than panicking either way.
fn collect_table(events: &mut Events<'_>) -> (Option<TableRow>, Vec<TableRow>) {
    let mut header = None;
    let mut rows = Vec::new();
    loop {
        match events.next() {
            Some((Event::Start(Tag::TableHead), _)) => {
                header = Some(collect_row(events, TagEnd::TableHead));
            }
            Some((Event::Start(Tag::TableRow), _)) => {
                rows.push(collect_row(events, TagEnd::TableRow));
            }
            Some((Event::End(TagEnd::Table), _)) | None => break,
            Some(_) => {}
        }
    }
    (header, rows)
}

fn collect_row(events: &mut Events<'_>, end_tag: TagEnd) -> TableRow {
    let mut cells = Vec::new();
    loop {
        match events.next() {
            Some((Event::Start(Tag::TableCell), _)) => cells.push(flatten_cell(events)),
            Some((Event::End(t), _)) if t == end_tag => break,
            None => break,
            Some(_) => {}
        }
    }
    cells
}

/// A cell's content is inline-only, so this mirrors `flatten_raw`'s inline handling, scoped
/// to one cell's own text and structure (byte ranges local to that cell).
fn flatten_cell(events: &mut Events<'_>) -> TableCell {
    let mut text = String::new();
    let mut structure: Structure = Vec::new();
    let mut stack: Vec<Mark> = Vec::new();
    let mut run_start = 0usize;
    loop {
        match events.next() {
            Some((Event::End(TagEnd::TableCell), _)) | None => break,
            Some((Event::Text(t), _)) => text.push_str(&t),
            Some((Event::Code(t), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                let start = text.len();
                text.push_str(&t);
                push_leaf(
                    start,
                    text.len(),
                    ProseRole::InlineCode,
                    &stack,
                    &mut structure,
                );
                run_start = text.len();
            }
            Some((Event::SoftBreak, _)) | Some((Event::HardBreak, _)) => text.push(' '),
            Some((Event::Start(Tag::Strong), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Strong).inside(stack.last().copied()));
            }
            Some((Event::End(TagEnd::Strong), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Some((Event::Start(Tag::Emphasis), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Emphasis).inside(stack.last().copied()));
            }
            Some((Event::End(TagEnd::Emphasis), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Some((Event::Start(Tag::Link { .. }), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Link).inside(stack.last().copied()));
            }
            Some((Event::End(TagEnd::Link), _)) => {
                flush_run(text.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Some(_) => {}
        }
    }
    flush_run(text.len(), &stack, &mut run_start, &mut structure);
    (text, structure)
}

fn display_width(text: &str) -> usize {
    Span::raw(text).width()
}

/// Pads `text` to `width` display columns for `align` (default: left), returning the padded
/// text and the number of spaces added before it (to shift `text`'s own marks).
fn pad_to_width(text: &str, width: usize, align: Alignment) -> (String, usize) {
    let total_pad = width.saturating_sub(display_width(text));
    let (left, right) = match align {
        Alignment::Right => (total_pad, 0),
        Alignment::Center => (total_pad / 2, total_pad - total_pad / 2),
        Alignment::Left | Alignment::None => (0, total_pad),
    };
    let mut padded = " ".repeat(left);
    padded.push_str(text);
    padded.push_str(&" ".repeat(right));
    (padded, left)
}

/// A separator cell honouring `:--`, `--:` and `:-:`; `width` is at least 3 in practice (see
/// `render_table`), so a centered cell always has room for both colons and at least one dash.
/// `saturating_sub` keeps this true even if that ever changed.
fn separator_cell(width: usize, align: Alignment) -> String {
    match align {
        Alignment::Left => format!(":{}", "-".repeat(width.saturating_sub(1))),
        Alignment::Right => format!("{}:", "-".repeat(width.saturating_sub(1))),
        Alignment::Center => format!(":{}:", "-".repeat(width.saturating_sub(2))),
        Alignment::None => "-".repeat(width),
    }
}

fn shift_structure(structure: Structure, by: usize) -> Structure {
    structure
        .into_iter()
        .map(|(r, m)| (r.start + by..r.end + by, m))
        .collect()
}

/// Fills the gaps `inner` (flat, sorted, covering byte range `0..len` of the same text)
/// leaves uncovered with `outer` alone, and combines `inner`'s own marks with it by
/// precedence, so a header cell's own marks (inline code, emphasis) still show through
/// the header's bold.
fn overlay(len: usize, outer: Mark, inner: &[(Range<usize>, Mark)]) -> Structure {
    let mut out = Vec::new();
    let mut pos = 0usize;
    for (r, m) in inner {
        if r.start > pos {
            out.push((pos..r.start, outer));
        }
        out.push((r.clone(), m.inside(Some(outer))));
        pos = r.end;
    }
    if pos < len {
        out.push((pos..len, outer));
    }
    out
}

/// One `| cell | cell |` row, its cells padded to `widths` by `aligns`. Pipes are always
/// `Dim`; header cells are additionally `Strong`, combined with their own marks.
fn render_row(
    cells: &TableRow,
    widths: &[usize],
    aligns: &[Alignment],
    is_header: bool,
) -> TableCell {
    let mut text = String::new();
    let mut structure: Structure = Vec::new();
    for (j, &width) in widths.iter().enumerate() {
        let (cell_text, cell_marks) = cells.get(j).cloned().unwrap_or_default();
        let align = aligns.get(j).copied().unwrap_or(Alignment::None);
        let (padded, left_pad) = pad_to_width(&cell_text, width, align);
        let local = shift_structure(cell_marks, left_pad);
        let local = if is_header {
            overlay(padded.len(), Mark::new(ProseRole::Strong), &local)
        } else {
            local
        };

        let pipe_pos = text.len();
        text.push('|');
        structure.push((pipe_pos..pipe_pos + 1, Mark::new(ProseRole::Dim)));
        text.push(' ');
        let content_start = text.len();
        text.push_str(&padded);
        text.push(' ');
        structure.extend(shift_structure(local, content_start));
    }
    let pipe_pos = text.len();
    text.push('|');
    structure.push((pipe_pos..pipe_pos + 1, Mark::new(ProseRole::Dim)));
    (text, structure)
}

fn render_separator(widths: &[usize], aligns: &[Alignment]) -> TableCell {
    let mut text = String::from("|");
    for (j, &width) in widths.iter().enumerate() {
        let align = aligns.get(j).copied().unwrap_or(Alignment::None);
        text.push(' ');
        text.push_str(&separator_cell(width, align));
        text.push(' ');
        text.push('|');
    }
    let len = text.len();
    (text, vec![(0..len, Mark::new(ProseRole::Dim))])
}

/// The most display columns a single cell can add to its column's width. A reply is
/// untrusted text: without this, one huge cell would pad every other row in the same
/// column out to its width, turning a table of a few thousand rows into gigabytes of
/// output. A cell wider than this is still shown in full, just unpadded (see
/// `pad_to_width`'s `saturating_sub`).
const MAX_CELL_CONTRIBUTION: usize = 200;

/// Renders a whole table to flattened text plus structure marks, both local to the table
/// (i.e. starting at byte `0`); the caller shifts them into the surrounding text. Columns
/// are padded to the widest cell (by display width, at least 3 so a centered separator
/// always fits) in that column across the header and every row.
fn render_table(
    header: &Option<TableRow>,
    rows: &[TableRow],
    alignments: &[Alignment],
) -> (String, Structure) {
    let columns = alignments.len().max(
        header
            .as_ref()
            .map_or(0, |h| h.len())
            .max(rows.iter().map(Vec::len).max().unwrap_or(0)),
    );
    let widths: Vec<usize> = (0..columns)
        .map(|j| {
            let mut w = 3usize;
            if let Some((t, _)) = header.as_ref().and_then(|h| h.get(j)) {
                w = w.max(display_width(t).min(MAX_CELL_CONTRIBUTION));
            }
            for row in rows {
                if let Some((t, _)) = row.get(j) {
                    w = w.max(display_width(t).min(MAX_CELL_CONTRIBUTION));
                }
            }
            w
        })
        .collect();
    let aligns: Vec<Alignment> = (0..columns)
        .map(|j| alignments.get(j).copied().unwrap_or(Alignment::None))
        .collect();

    let mut out = String::new();
    let mut structure: Structure = Vec::new();
    let append = |out: &mut String, structure: &mut Structure, (text, marks): TableCell| {
        if !out.is_empty() {
            out.push('\n');
        }
        let base = out.len();
        out.push_str(&text);
        structure.extend(shift_structure(marks, base));
    };

    if let Some(h) = header {
        append(
            &mut out,
            &mut structure,
            render_row(h, &widths, &aligns, true),
        );
        append(&mut out, &mut structure, render_separator(&widths, &aligns));
    }
    for row in rows {
        append(
            &mut out,
            &mut structure,
            render_row(row, &widths, &aligns, false),
        );
    }
    (out, structure)
}

/// Shared by `flatten` and `flatten_lines`: runs the markdown parser once and records the
/// output byte range of every fenced or indented code block (with its fence info string, empty
/// for an indented block) and every structural prose mark (headings, quotes, emphasis, links,
/// inline code, list markers), flattened from a style stack to flat, non-overlapping ranges,
/// alongside the same flattened text `flatten` has always produced.
///
/// The offset iterator gives every event's source range; `separate` uses it (via
/// `blank_lines_before`) to copy the source layout (blank lines, line breaks, indentation,
/// ordered numbers) and leave out only the markup, at every level of nesting.
fn flatten_raw(clean: &str) -> (String, FencedRanges, Structure) {
    let mut out = String::new();
    let mut fenced = Vec::new();
    let mut structure: Structure = Vec::new();
    // Completed line ranges so far, the current (still open) line's own start, and the
    // fence's info string. A fenced or indented block's `Text` can arrive as more than one
    // event - every line of a quoted or list-nested block does, since `pulldown_cmark` must
    // stop to skip each line's own `>` or indentation - so both this and `Event::Text` below
    // track line boundaries incrementally rather than assuming one event holds the whole
    // block. The `bool` defers a quoted continuation line's own marker: it is set once a
    // line's `\n` is written, and paid off only once more code text actually follows (later
    // in this `Text` event or a later one) - so the fence's or the block's very last line
    // never gets a trailing marker with nothing after it.
    let mut open_fence: Option<(Vec<Range<usize>>, usize, bool, String)> = None;
    let mut stack: Vec<Mark> = Vec::new();
    let mut run_start = 0usize;
    let mut quote_depth = 0u32;
    let mut order_stack: Vec<Option<u64>> = Vec::new();
    // Set by `Start(Item)` for the event right after its marker, so that event's `Start`
    // handler (if it is a `Paragraph`) can skip its own separator and indentation: it
    // continues the marker's own line, not a new one.
    let mut just_opened_item = false;
    // Set by `Start(BlockQuote)` for the event right after it opens, so that event's own
    // `Start` handler (a `Paragraph` or an `Item`) can skip its own separator: the quote
    // already wrote it. `Start(List)` only ever sits between a quote and its first item, and
    // never writes anything of its own, so it forwards the flag through unchanged.
    let mut just_opened_quote = false;
    let mut events: Events<'_> = Parser::new_ext(clean, Options::ENABLE_TABLES)
        .into_offset_iter()
        .peekable();
    while let Some((event, range)) = events.next() {
        let opened_item = std::mem::take(&mut just_opened_item);
        let opened_quote = std::mem::take(&mut just_opened_quote);
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let at_line_start = open_block(&mut out, clean, range.start, opened_quote);
                if quote_depth > 0 && at_line_start {
                    push_quote_marker(&mut out, quote_depth);
                }
                open_fence = Some((Vec::new(), out.len(), false, info.to_string()));
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                let at_line_start = open_block(&mut out, clean, range.start, opened_quote);
                if quote_depth > 0 && at_line_start {
                    push_quote_marker(&mut out, quote_depth);
                }
                open_fence = Some((Vec::new(), out.len(), false, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((mut lines, line_start, marker_pending, info)) = open_fence.take() {
                    // Only a real, unterminated final line (EOF inside an unfinished fence)
                    // needs this: every line `Event::Text` itself completes with a `\n` is
                    // already in `lines`, and a deferred marker still pending here means
                    // nothing followed it to mark - no line to add.
                    if !marker_pending && out.len() > line_start {
                        lines.push(line_start..out.len());
                    }
                    fenced.push((lines, info));
                }
            }
            Event::Code(t) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                let start = out.len();
                out.push_str(&t);
                push_leaf(
                    start,
                    out.len(),
                    ProseRole::InlineCode,
                    &stack,
                    &mut structure,
                );
                run_start = out.len();
            }
            Event::Text(t) => {
                if let Some((lines, line_start, marker_pending, _)) = &mut open_fence {
                    // Code text, not prose (prose's own line breaks always arrive as
                    // `SoftBreak`/`HardBreak`, never embedded in `Text`). Split on every `\n`
                    // so each line gets its own recorded range, excluding any marker, for the
                    // highlighter; reassembling just those ranges with `\n` in between (done
                    // later, in `build_blocks`) reconstructs exactly the same text the
                    // highlighter always saw, marker or not. A completed line's own `\n` is
                    // written right away, since the source needs it regardless of what comes
                    // next; the *marker* for the line after it is deferred (`marker_pending`)
                    // until something is actually about to be written on that line - flushed
                    // below, or never, if nothing follows before `Event::End` (see there).
                    let mut rest: &str = &t;
                    while let Some(nl) = rest.find('\n') {
                        if *marker_pending {
                            if quote_depth > 0 {
                                push_quote_marker(&mut out, quote_depth);
                            }
                            *line_start = out.len();
                            *marker_pending = false;
                        }
                        out.push_str(&rest[..nl]);
                        lines.push(*line_start..out.len());
                        out.push('\n');
                        *marker_pending = true;
                        rest = &rest[nl + 1..];
                    }
                    if !rest.is_empty() {
                        if *marker_pending {
                            if quote_depth > 0 {
                                push_quote_marker(&mut out, quote_depth);
                            }
                            *line_start = out.len();
                            *marker_pending = false;
                        }
                        out.push_str(rest);
                    }
                } else {
                    out.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                out.push('\n');
                if quote_depth > 0 {
                    push_quote_marker(&mut out, quote_depth);
                }
                // The continuation line's own source indentation (e.g. a list item's
                // content column) is not part of any event's text, so it is read directly
                // from where the next event's content starts.
                if let Some((_, next_range)) = events.peek() {
                    let indent = source_indent(clean, next_range.start);
                    for _ in 0..indent {
                        out.push(' ');
                    }
                }
            }
            Event::Rule => {
                let at_line_start = open_block(&mut out, clean, range.start, opened_quote);
                if quote_depth > 0 && at_line_start {
                    push_quote_marker(&mut out, quote_depth);
                }
                out.push_str("───");
            }
            Event::Start(Tag::Paragraph) => {
                // The paragraph right after a list marker continues the marker's own line,
                // and the paragraph right after a quote's own opening already had its
                // separator written by the quote: neither needs its own.
                let at_line_start =
                    open_block(&mut out, clean, range.start, opened_item || opened_quote);
                if !opened_item {
                    let indent = source_indent(clean, range.start);
                    for _ in 0..indent {
                        out.push(' ');
                    }
                }
                if quote_depth > 0 && at_line_start {
                    push_quote_marker(&mut out, quote_depth);
                }
            }
            Event::End(TagEnd::Paragraph) => {}
            Event::Start(Tag::Heading { .. }) => {
                let at_line_start = open_block(&mut out, clean, range.start, opened_quote);
                if quote_depth > 0 && at_line_start {
                    push_quote_marker(&mut out, quote_depth);
                }
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Heading).inside(stack.last().copied()));
            }
            Event::End(TagEnd::Heading(_)) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Event::Start(Tag::BlockQuote(_)) => {
                // A nested quote never writes a marker of its own - whatever content starts
                // its first line (a paragraph, an item, ...) does, already at this deeper
                // `quote_depth` - but like any other block it must skip its own separator
                // when it is itself the thing an enclosing quote just opened onto.
                open_block(&mut out, clean, range.start, opened_quote);
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Quote).inside(stack.last().copied()));
                quote_depth += 1;
                just_opened_quote = true;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
                quote_depth -= 1;
            }
            Event::Start(Tag::Strong) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Strong).inside(stack.last().copied()));
            }
            Event::End(TagEnd::Strong) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Event::Start(Tag::Emphasis) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Emphasis).inside(stack.last().copied()));
            }
            Event::End(TagEnd::Emphasis) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Event::Start(Tag::Link { .. }) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Link).inside(stack.last().copied()));
            }
            Event::End(TagEnd::Link) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
            }
            Event::Start(Tag::List(start)) => {
                // No `separate` here: a list's range starts at the exact same source
                // position as its first item's (`pulldown_cmark` reports them identically),
                // so the first `Item`'s own `separate` call below already accounts for the
                // gap before the list; calling it here too would double-count it. A list is
                // never itself the thing a quote just opened onto, only its first item is,
                // so the flag is passed through unchanged rather than consumed here.
                order_stack.push(start);
                just_opened_quote = opened_quote;
            }
            Event::End(TagEnd::List(_)) => {
                order_stack.pop();
            }
            Event::Start(Tag::Item) => {
                // Blank-line aware: a loose list's blank line between items is source
                // layout, not markup, and must be kept, same as between top-level blocks.
                // Skipped when a quote just opened directly onto this item (a list as the
                // first thing in a quote): the quote already wrote its own separator.
                let at_line_start = open_block(&mut out, clean, range.start, opened_quote);
                let indent = source_indent(clean, range.start);
                for _ in 0..indent {
                    out.push(' ');
                }
                if quote_depth > 0 && at_line_start {
                    push_quote_marker(&mut out, quote_depth);
                }
                let marker = match order_stack.last_mut() {
                    Some(Some(n)) => {
                        let text = format!("{n}. ");
                        *n += 1;
                        text
                    }
                    _ => format!(
                        "{} ",
                        UNORDERED_MARKERS[(indent / 4) % UNORDERED_MARKERS.len()]
                    ),
                };
                let marker_start = out.len();
                out.push_str(&marker);
                push_leaf(
                    marker_start,
                    out.len(),
                    ProseRole::ListMarker,
                    &stack,
                    &mut structure,
                );
                run_start = out.len();
                just_opened_item = true;
                if matches!(events.peek(), Some((Event::Start(Tag::CodeBlock(_)), _))) {
                    out.push('\n');
                }
            }
            // Idempotent: a nested list's own last item already ended its own line.
            Event::End(TagEnd::Item) => ensure_newline(&mut out),
            Event::Start(Tag::Table(alignments)) => {
                let at_line_start = open_block(&mut out, clean, range.start, opened_quote);
                let (header, rows) = collect_table(&mut events);
                let (table_text, table_structure) = render_table(&header, &rows, &alignments);
                let (table_text, table_structure) =
                    quote_every_line(&table_text, table_structure, quote_depth, at_line_start);
                let base = out.len();
                out.push_str(&table_text);
                structure.extend(shift_structure(table_structure, base));
                run_start = out.len();
            }
            _ => {}
        }
    }
    flush_run(out.len(), &stack, &mut run_start, &mut structure);
    (out, fenced, structure)
}

/// Flattens markdown assistant/user text to plain lines for the terminal transcript.
/// Control characters are removed and invisible/bidi characters escaped first (keeping the
/// joiners prose needs), before parsing, so the parser's source ranges line up with what is
/// actually shown.
pub fn flatten(src: &str) -> String {
    let clean = visible_prose(src);
    let (out, _, _) = flatten_raw(&clean);
    out.trim_end().to_string()
}

/// Same flattened text as `flatten`, split into lines with paint metadata: the joined
/// `FlatLine::text` values (with `\n`) equal `flatten(src)` exactly.
pub(crate) fn flatten_lines(src: &str) -> Vec<FlatLine> {
    let clean = visible_prose(src);
    let (out, fenced, structure) = flatten_raw(&clean);
    let trimmed_len = out.trim_end().len();
    let text = &out[..trimmed_len];

    let blocks = build_blocks(text, fenced);
    split_lines(text, &blocks, &structure)
}

/// A line entirely cut by `trim_end` has `start >= text.len()` (it was part of the reply
/// that no longer exists); dropping just that line here, rather than the whole block, keeps a
/// block's own interior blank lines (real source layout) from being mistaken for trimmed-away
/// ones, which only ever happen at the very end of the whole document. A block left with no
/// lines at all (every one of them cut) is dropped entirely.
fn build_blocks(text: &str, fenced: FencedRanges) -> Vec<Block> {
    fenced
        .into_iter()
        .filter_map(|(raw_lines, info)| {
            let lines: Vec<Range<usize>> = raw_lines
                .into_iter()
                .filter(|r| r.start < text.len())
                .map(|r| r.start..r.end.min(text.len()))
                .collect();
            if lines.is_empty() {
                return None;
            }
            // `code` expects every line's own trailing `\n` (the last one optional), not
            // lines joined only *between* each other, since an entirely blank line has
            // nothing for a separator `\n` to separate it from.
            let block_text: String = lines
                .iter()
                .map(|r| text[r.clone()].to_string() + "\n")
                .collect();
            Some(Block {
                code: code(&info, &block_text),
                lines,
            })
        })
        .collect()
}

/// Whether the code line `range` (one of a code block's own `lines`) lies on the physical
/// screen line `span`: plain containment, so a blank code line (`range` empty) still matches
/// the span that holds its quote or list marker rather than only an equally empty span, and a
/// line glued to preceding text (e.g. right after a list item marker) still matches even
/// though `span` starts before `range` does.
fn line_matches(range: &Range<usize>, span: &Range<usize>) -> bool {
    span.start <= range.start && range.end <= span.end
}

/// Byte ranges of each flattened line, in order. The last `\n` in `text` (if any) never starts
/// a further trailing empty line.
fn line_spans(text: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut offset = 0usize;
    for part in text.split('\n') {
        let end = offset + part.len();
        spans.push(offset..end);
        offset = end + 1;
    }
    if spans.last().is_some_and(|r| r.is_empty()) {
        spans.pop();
    }
    spans
}

fn split_lines(text: &str, blocks: &[Block], structure: &[(Range<usize>, Mark)]) -> Vec<FlatLine> {
    if text.is_empty() {
        return Vec::new();
    }
    let spans = line_spans(text);

    // `spans` and `blocks` are both already in byte-position order, and a block's own
    // `lines` are exactly the consecutive spans it occupies (never interleaved with another
    // block's), so one forward pass needs only two cursors: `block_idx`, the next
    // not-yet-started block, and `current`, the block (if any) whose lines this and the
    // following spans are still consuming - `Some((b, i))` means "span i of block `b`".
    // `current` is only ever set by matching `blocks[block_idx].lines[0]` (a block's first
    // line may be glued to preceding text, e.g. a list item marker, so that match alone needs
    // the general overlap check); every later line of the same block is consumed by position
    // alone, without re-checking the match, since construction already guarantees it is next.
    let mut lines = Vec::with_capacity(spans.len());
    let mut block_idx = 0usize;
    let mut current: Option<(usize, usize)> = None;
    let mut structure_idx = 0usize;
    for span in spans {
        let entry = match current {
            Some((b, i)) if i < blocks[b].lines.len() => Some((b, i)),
            _ if block_idx < blocks.len() && line_matches(&blocks[block_idx].lines[0], &span) => {
                let b = block_idx;
                block_idx += 1;
                Some((b, 0))
            }
            _ => None,
        };
        let line_text = text[span.clone()].to_string();
        let mut paint = Paint::Plain;
        if let Some((b, i)) = entry {
            let block = &blocks[b];
            if let Some(doc) = &block.code {
                let start = block.lines[i].start.max(span.start) - span.start;
                paint = Paint::Code {
                    start,
                    line: doc.line(i),
                };
            }
            current = Some((b, i + 1));
        } else {
            current = None;
            while structure_idx < structure.len() && structure[structure_idx].0.end <= span.start {
                structure_idx += 1;
            }
            let mut local: Vec<(Range<usize>, Mark)> = Vec::new();
            let mut j = structure_idx;
            while j < structure.len() && structure[j].0.start < span.end {
                let (r, mark) = &structure[j];
                if r.end > span.start {
                    local.push((
                        r.start.max(span.start) - span.start..r.end.min(span.end) - span.start,
                        *mark,
                    ));
                }
                j += 1;
            }
            let marks = prose_marks(&line_text, &local, |name| slash::builtin(name).is_some());
            if !marks.is_empty() {
                paint = Paint::Marks(marks);
            }
        }
        lines.push(FlatLine {
            text: line_text,
            paint,
        });
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markup() {
        assert_eq!(flatten("**bold** `code`"), "bold code");
    }

    #[test]
    fn drops_control_characters() {
        assert_eq!(flatten("hi\u{7}there"), "hithere");
    }

    fn joined(lines: &[FlatLine]) -> String {
        lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn highlight_chat_flatten_lines_matches_flatten_on_varied_input() {
        let samples = [
            "plain text",
            "**bold** and `code`",
            "- item one\n- item two",
            "- item\n\n```rust,ignore\nfn main() {}\n```\n\nafter",
            "para one\n\npara two\n\n\nafter blank lines",
            "```\nunlabelled\n```",
            "    indented code stays plain",
            "> quote\n>> nested quote",
            "- item\n  - nested item\n- another",
            "see [here](https://example.com) and more",
        ];
        for src in samples {
            let flat = flatten_lines(src);
            assert_eq!(joined(&flat), flatten(src), "mismatch for {src:?}");
        }
    }

    #[test]
    fn highlight_chat_inline_code_is_painted_inline() {
        let flat = flatten_lines("see `code` here");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&flat[0].text[marks[0].0.clone()], "code");
                assert_eq!(marks[0].1.role, ProseRole::InlineCode);
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_heading_gets_a_heading_mark() {
        let flat = flatten_lines("# Title");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&flat[0].text[marks[0].0.clone()], "Title");
                assert_eq!(marks[0].1.role, ProseRole::Heading);
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_list_marker_gets_its_own_mark() {
        let flat = flatten_lines("- item");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&flat[0].text[marks[0].0.clone()], "● ");
                assert_eq!(marks[0].1.role, ProseRole::ListMarker);
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_link_text_gets_a_link_mark() {
        let flat = flatten_lines("see [here](https://example.com) now");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&flat[0].text[marks[0].0.clone()], "here");
                assert_eq!(marks[0].1.role, ProseRole::Link);
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_blockquote_gets_a_quote_mark() {
        let flat = flatten_lines("> quoted text");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0].1.role, ProseRole::Quote);
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_labelled_fence_is_painted_code() {
        let flat = flatten_lines("```rust,ignore\nfn main() {}\n```");
        assert_eq!(flat.len(), 1);
        assert!(matches!(flat[0].paint, Paint::Code { start: 0, .. }));
    }

    #[test]
    fn highlight_chat_unlabelled_fence_stays_plain() {
        let flat = flatten_lines("```\nplain fence\n```");
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].paint, Paint::Plain);
    }

    #[test]
    fn highlight_chat_indented_block_stays_plain() {
        let flat = flatten_lines("    indented code");
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].paint, Paint::Plain);
    }

    fn code_line_debug(flat: &[FlatLine], needle: &str) -> String {
        match &flat
            .iter()
            .find(|l| l.text.contains(needle))
            .unwrap_or_else(|| panic!("expected a line containing {needle:?}"))
            .paint
        {
            Paint::Code { line, .. } => format!("{line:?}"),
            other => panic!("expected code paint for {needle:?}, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_blank_first_line_gets_the_right_line_index() {
        let flat = flatten_lines("```rust\n\nfn main() {}\n```");
        let blank = flat
            .iter()
            .position(|l| l.text.is_empty())
            .expect("expected the blank first line");
        assert_eq!(code_line_debug_at(&flat, blank), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(1)");
    }

    #[test]
    fn highlight_chat_blank_middle_line_gets_the_right_line_index() {
        let flat = flatten_lines("```rust\nlet a = 1;\n\nfn main() {}\n```");
        assert_eq!(code_line_debug(&flat, "let a"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(2)");
    }

    #[test]
    fn highlight_chat_consecutive_fenced_blocks_reset_the_line_index_per_block() {
        let flat = flatten_lines("```text\na\n```\n```text\nb\nc\n```");
        assert_eq!(code_line_debug(&flat, "a"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "b"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "c"), "CodeLine(1)");
    }

    #[test]
    fn highlight_chat_code_after_a_list_marker_gets_its_own_line() {
        let src = "- ```rust\n\n  // c\n  fn main() {}\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert!(
            flat[0].text.starts_with('●'),
            "marker should be alone on its own line, got {:?}",
            flat[0].text
        );
        let blank = flat
            .iter()
            .skip(1)
            .position(|l| l.text.is_empty())
            .expect("expected the fence's own blank first line");
        assert_eq!(code_line_debug_at(&flat, blank + 1), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "// c"), "CodeLine(1)");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(2)");
    }

    #[test]
    fn highlight_chat_block_glued_to_text_in_a_tight_item_without_a_blank_first_line() {
        let flat = flatten_lines("- Example:\n  ```rust\n  fn main() {}\n  ```");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(0)");
    }

    #[test]
    fn highlight_chat_blank_first_line_glued_to_text_in_a_tight_item_does_not_shift_the_index() {
        let src = "- Example:\n  ```rust\n\n  // c\n  fn main() {}\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(code_line_debug(&flat, "// c"), "CodeLine(1)");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(2)");
    }

    #[test]
    fn highlight_chat_two_real_blocks_glued_to_a_marker_stay_correctly_indexed() {
        let src = "- ```rust\n  fn a() {}\n  ```\n  ```rust\n  fn b() {}\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(code_line_debug(&flat, "fn a"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "fn b"), "CodeLine(0)");
    }

    #[test]
    fn highlight_chat_empty_fence_sharing_a_marker_line_still_paints_later_inline_code() {
        let src = "- ```\n  ```\n  `x`";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(flat.len(), 2);
        assert!(flat[0].text.starts_with('●'));
        match &flat[1].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&flat[1].text[marks[0].0.clone()], "x");
                assert_eq!(marks[0].1.role, ProseRole::InlineCode);
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_empty_fence_between_two_real_ones_does_not_shift_either() {
        let src =
            "- ```rust\n  fn a() {}\n  ```\n  ```\n  ```\n  ```rust\n  fn b() {}\n  // c\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(code_line_debug(&flat, "fn a"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "fn b"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "// c"), "CodeLine(1)");
    }

    #[test]
    fn highlight_chat_blank_only_fence_cut_by_trim_end_vanishes_entirely() {
        let src = "before\n```text\n\n\n```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].text, "before");
        assert_eq!(flat[0].paint, Paint::Plain);
    }

    #[test]
    fn highlight_chat_blank_only_fence_in_the_middle_gets_correct_indices() {
        let src = "before\n\n```text\n\n\n```\n\nafter";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        // The blank line before and after the fence are kept too (source layout), so there
        // are 4 blank lines in all: the separator, the fence's own two, the separator.
        let blanks: Vec<_> = flat.iter().filter(|l| l.text.is_empty()).collect();
        assert_eq!(blanks.len(), 4);
        assert_eq!(format!("{:?}", blanks[0].paint), "Plain");
        assert_eq!(
            format!("{:?}", blanks[1].paint),
            "Code { start: 0, line: CodeLine(0) }"
        );
        assert_eq!(
            format!("{:?}", blanks[2].paint),
            "Code { start: 0, line: CodeLine(1) }"
        );
        assert_eq!(format!("{:?}", blanks[3].paint), "Plain");
    }

    #[test]
    fn highlight_chat_split_lines_handles_an_empty_block_without_panicking() {
        let text = "a\nb";
        let lines: Vec<Range<usize>> = std::iter::once(1..1).collect();
        let blocks = vec![Block { lines, code: None }];
        let lines = split_lines(text, &blocks, &[]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].paint, Paint::Plain);
        assert_eq!(lines[1].paint, Paint::Plain);
    }

    #[test]
    fn highlight_chat_split_lines_handles_an_inline_span_crossing_a_line_break() {
        // Not reachable through real markdown (an inline code span's content cannot contain
        // a raw newline), but `split_lines` must still clip such a mark per line rather than
        // panic or lose it, so it is driven directly with a hand-built structure mark.
        let text = "ab\ncd";
        let structure = vec![(1..4, Mark::new(ProseRole::InlineCode))];
        let lines = split_lines(text, &[], &structure);
        assert_eq!(lines.len(), 2);
        match &lines[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0].0, 1..2);
            }
            other => panic!("expected marked paint on line 0, got {other:?}"),
        }
        match &lines[1].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0].0, 0..1);
            }
            other => panic!("expected marked paint on line 1, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_several_inline_spans_on_one_line_are_all_painted() {
        let flat = flatten_lines("see `a` and `b` and `c` here");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 3);
                for (r, mark) in marks {
                    assert_eq!(flat[0].text[r.clone()].len(), 1);
                    assert_eq!(mark.role, ProseRole::InlineCode);
                }
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_block_cut_by_trim_end_still_resolves() {
        let src = "```rust\nfn f() {}\n\n```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(code_line_debug(&flat, "fn f"), "CodeLine(0)");
    }

    #[test]
    fn highlight_chat_split_lines_scales_with_many_tiny_fences() {
        let mut src = String::new();
        for _ in 0..20_000 {
            src.push_str("```text\nx\n```\n");
        }
        let start = std::time::Instant::now();
        let flat = flatten_lines(&src);
        let elapsed = start.elapsed();
        assert_eq!(flat.iter().filter(|l| l.text == "x").count(), 20_000);
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "took {elapsed:?}; quadratic block matching would take far longer at this size"
        );
    }

    #[test]
    fn highlight_chat_split_lines_scales_with_many_inline_spans() {
        let mut src = String::new();
        for _ in 0..20_000 {
            // A blank line between each keeps them as separate paragraphs (and thus separate
            // flattened lines), and that blank line is itself kept (source layout): 20,000
            // content lines with a blank line between each consecutive pair.
            src.push_str("see `a` here\n\n");
        }
        let start = std::time::Instant::now();
        let flat = flatten_lines(&src);
        let elapsed = start.elapsed();
        assert_eq!(flat.len(), 39_999);
        assert!(matches!(&flat[0].paint, Paint::Marks(m) if m.len() == 1));
        assert!(matches!(&flat[39_998].paint, Paint::Marks(m) if m.len() == 1));
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "took {elapsed:?}; quadratic inline-span scanning would take far longer at this size"
        );
    }

    fn code_line_debug_at(flat: &[FlatLine], index: usize) -> String {
        match &flat[index].paint {
            Paint::Code { line, .. } => format!("{line:?}"),
            other => panic!("expected code paint at line {index}, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_empty_fence_before_a_real_one_does_not_shift_its_colours() {
        let src = "- ```\n  ```\n  ```rust\n  fn a() {}\n  // b\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        let a_line = flat
            .iter()
            .find(|l| l.text.contains("fn a"))
            .expect("expected the first real-block line");
        match &a_line.paint {
            Paint::Code { start, line } => {
                assert_eq!(*start, 0);
                assert_eq!(format!("{line:?}"), "CodeLine(0)");
            }
            other => panic!("expected code paint, got {other:?}"),
        }
        assert_eq!(code_line_debug(&flat, "// b"), "CodeLine(1)");
    }

    #[test]
    fn highlight_chat_split_lines_handles_a_5000_line_fence() {
        let mut body = String::new();
        for _ in 0..5_000 {
            body.push_str("x\n");
        }
        let src = format!("```text\n{body}```");
        let start = std::time::Instant::now();
        let flat = flatten_lines(&src);
        let elapsed = start.elapsed();
        assert_eq!(flat.len(), 5_000);
        assert_eq!(code_line_debug_at(&flat, 0), "CodeLine(0)");
        assert_eq!(code_line_debug_at(&flat, 2_500), "CodeLine(2500)");
        assert_eq!(code_line_debug_at(&flat, 4_999), "CodeLine(4999)");
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "took {elapsed:?}; a per-line newline recount from the block start would be much slower"
        );
    }

    fn code_line_index(line: &CodeLine) -> usize {
        let debug = format!("{line:?}");
        debug
            .strip_prefix("CodeLine(")
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("unexpected CodeLine Debug output: {debug:?}"))
    }

    /// Independent of `split_lines`: for each flattened line, finds the (at most one)
    /// non-empty block it belongs to by interval containment, then derives the expected
    /// line index by counting the `\n` bytes between that block's start and the line's
    /// start, rather than by any forward-cursor bookkeeping.
    fn reference_classify(src: &str) -> Vec<Option<(usize, usize)>> {
        let clean = visible_prose(src);
        let (out, fenced, _inline) = flatten_raw(&clean);
        let text = out[..out.trim_end().len()].to_string();
        let blocks = build_blocks(&text, fenced);
        line_spans(&text)
            .into_iter()
            .map(|span| {
                let block = blocks.iter().find(|b| {
                    let block_start = b.lines.first().unwrap().start;
                    let block_end = b.lines.last().unwrap().end;
                    // A block's very last line, if blank, leaves `block_end == span.start`
                    // for that line's own point: match it by exact position instead of
                    // falling through the ordinary "strictly inside" check below.
                    if span.start == span.end {
                        (block_start <= span.start && span.start < block_end)
                            || block_end == span.start
                    } else {
                        block_start < span.end && block_end > span.start
                    }
                })?;
                block.code.as_ref()?;
                let block_start = block.lines.first().unwrap().start;
                let start = block_start.max(span.start) - span.start;
                let index = if span.start <= block_start {
                    0
                } else {
                    text[block_start..span.start]
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count()
                };
                Some((start, index))
            })
            .collect()
    }

    // `ListMarker`: the fence starts right after the list marker on its own source line, so
    // it is always pushed to its own line. `ListText` puts ordinary text before it instead,
    // which shares the marker's line.
    #[derive(Clone, Copy)]
    enum DiffContext {
        Top,
        ListMarker,
        ListText,
    }

    #[allow(clippy::too_many_arguments)]
    fn build_differential_message(
        context: DiffContext,
        blank_first: usize,
        blank_middle: bool,
        blank_last: bool,
        empty_before: bool,
        label: &str,
        leading_inline: bool,
        trailing_text: bool,
    ) -> String {
        let mut content = Vec::new();
        for _ in 0..blank_first {
            content.push(String::new());
        }
        content.push("// c".to_string());
        if blank_middle {
            content.push(String::new());
        }
        content.push("fn main() {}".to_string());
        if blank_last {
            content.push(String::new());
        }

        let mut body = Vec::new();
        if empty_before {
            body.push("```".to_string());
            body.push("```".to_string());
        }
        body.push(format!("```{label}"));
        body.extend(content);
        body.push("```".to_string());

        let mut lines = Vec::new();
        if leading_inline {
            lines.push("see `z` here".to_string());
            lines.push(String::new());
        }
        match context {
            DiffContext::Top => lines.extend(body),
            DiffContext::ListMarker => {
                lines.push(format!("- {}", body[0]));
                lines.extend(body[1..].iter().map(|l| format!("  {l}")));
            }
            DiffContext::ListText => {
                lines.push("- Example:".to_string());
                lines.extend(body.iter().map(|l| format!("  {l}")));
            }
        }
        if trailing_text {
            lines.push(String::new());
            lines.push("after".to_string());
        }
        lines.join("\n")
    }

    fn differential_sources() -> Vec<String> {
        let contexts = [
            DiffContext::Top,
            DiffContext::ListMarker,
            DiffContext::ListText,
        ];
        let mut sources = Vec::new();
        for &context in &contexts {
            for blank_first in 0..=2usize {
                for &blank_middle in &[false, true] {
                    for &empty_before in &[false, true] {
                        for &label in &["rust", ""] {
                            for &leading_inline in &[false, true] {
                                for &blank_last in &[false, true] {
                                    for &trailing_text in &[false, true] {
                                        // An unobserved blank last line is already covered by
                                        // `highlight_chat_blank_only_fence_cut_by_trim_end_vanishes_entirely`'s
                                        // family; here it would just be `trim_end`-clipped away.
                                        if blank_last && !trailing_text {
                                            continue;
                                        }
                                        sources.push(build_differential_message(
                                            context,
                                            blank_first,
                                            blank_middle,
                                            blank_last,
                                            empty_before,
                                            label,
                                            leading_inline,
                                            trailing_text,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        sources
    }

    #[test]
    fn highlight_chat_split_lines_matches_a_newline_counting_reference() {
        let sources = differential_sources();
        let mut checked = 0usize;
        for src in &sources {
            let flat = flatten_lines(src);
            assert_eq!(joined(&flat), flatten(src), "text mismatch for {src:?}");
            let expected = reference_classify(src);
            assert_eq!(
                flat.len(),
                expected.len(),
                "line count mismatch for {src:?}"
            );
            for (i, (line, want)) in flat.iter().zip(expected.iter()).enumerate() {
                let got = match &line.paint {
                    Paint::Code { start, line } => Some((*start, code_line_index(line))),
                    _ => None,
                };
                assert_eq!(&got, want, "line {i} mismatch for {src:?}: {:?}", line.text);
            }
            checked += 1;
        }
        assert!(
            checked >= 400,
            "expected at least 400 generated messages, got {checked}"
        );
    }

    #[test]
    fn source_layout_is_kept() {
        let src = "line one\nline two\n\n\nsecond paragraph";
        assert_eq!(flatten(src), src);
    }

    #[test]
    fn bullets_follow_depth() {
        let mut src = String::new();
        for depth in 0..8usize {
            src.push_str(&" ".repeat(depth * 4));
            src.push_str("- item\n");
        }
        let flat = flatten_lines(&src);
        assert_eq!(flat.len(), 8);
        for (i, sym) in "●◎○◆◇►•●".chars().enumerate() {
            assert!(
                flat[i].text.trim_start().starts_with(sym),
                "line {i} ({:?}) should start with {sym}",
                flat[i].text
            );
        }
    }

    #[test]
    fn ordered_numbers_stay() {
        let src = "5. five\n6. six\n7. seven";
        assert_eq!(flatten(src), src);
    }

    #[test]
    fn tables_align_with_wide_characters() {
        let src = "| Name | 名前 |\n| --- | --- |\n| Ann | 安 |";
        let flat = flatten_lines(src);
        assert_eq!(flat.len(), 3);

        fn pipe_columns(text: &str) -> Vec<usize> {
            text.match_indices('|')
                .map(|(i, _)| display_width(&text[..i]))
                .collect()
        }
        let header_pipes = pipe_columns(&flat[0].text);
        assert_eq!(header_pipes, pipe_columns(&flat[1].text));
        assert_eq!(header_pipes, pipe_columns(&flat[2].text));

        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert!(marks.iter().any(|(_, m)| m.role == ProseRole::Strong));
                assert!(marks.iter().any(|(_, m)| m.role == ProseRole::Dim));
            }
            other => panic!("expected a marked header row, got {other:?}"),
        }
        match &flat[1].paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0].1.role, ProseRole::Dim);
                assert_eq!(marks[0].0, 0..flat[1].text.len());
            }
            other => panic!("expected a fully dim separator row, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_split_lines_scales_with_a_large_table() {
        let mut src = String::from("| a | b | c |\n| --- | --- | --- |\n");
        for i in 0..5_000 {
            src.push_str(&format!("| {i} | x | y |\n"));
        }
        let start = std::time::Instant::now();
        let flat = flatten_lines(&src);
        let elapsed = start.elapsed();
        assert_eq!(flat.len(), 5_002);
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "took {elapsed:?}; quadratic table rendering would take far longer at this size"
        );
    }

    #[test]
    fn a_rule_is_dashes_only() {
        let src = "before\n\n---\n\nafter";
        assert_eq!(flatten(src), "before\n\n───\n\nafter");
    }

    #[test]
    fn bold_in_a_quote_keeps_the_quote_role() {
        let flat = flatten_lines("> **bold** text");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                assert!(!marks.is_empty());
                assert!(marks.iter().all(|(_, m)| m.role == ProseRole::Quote));
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn an_unfinished_table_or_fence_does_not_panic() {
        for src in [
            "| a | b |\n| --- | --- |\n| 1 |",
            "```rust\nfn f() {\nlet x = 1;",
            "| a | b\n| --- |",
            "> quote without end",
            "> | a | b |\n> | --- | --- |\n> | 1 |",
            "> ```rust\n> fn f() {\n> let x = 1;",
            "> > nested quote without end",
        ] {
            let _ = flatten_lines(src);
            let _ = flatten(src);
        }
    }

    #[test]
    fn a_loose_ordered_list_keeps_its_blank_line_without_breaking_the_marker() {
        let src = "1. a\n\n2. b";
        assert_eq!(flatten(src), "1. a\n\n2. b");
    }

    #[test]
    fn a_loose_unordered_list_keeps_its_blank_line_without_breaking_the_marker() {
        let src = "- a\n\n- b";
        assert_eq!(flatten(src), "● a\n\n● b");
    }

    #[test]
    fn a_loose_nested_list_keeps_its_blank_lines_without_breaking_any_marker() {
        let src = "- a\n\n  - b\n\n- c";
        assert_eq!(flatten(src), "● a\n\n  ● b\n\n● c");
    }

    #[test]
    fn an_item_with_two_paragraphs_keeps_the_blank_line_between_them() {
        let src = "- first\n\n  second";
        assert_eq!(flatten(src), "● first\n\n  second");
    }

    #[test]
    fn a_soft_break_keeps_the_continuation_lines_indentation() {
        let src = "- one\n  two";
        assert_eq!(flatten(src), "● one\n  two");
    }

    #[test]
    fn a_hard_break_keeps_the_continuation_lines_indentation() {
        let src = "- one  \n  two";
        assert_eq!(flatten(src), "● one\n  two");
    }

    #[test]
    fn a_huge_cell_does_not_blow_up_the_whole_table() {
        let mut src = String::from("| a | b |\n| :-- | --: |\n");
        src.push_str(&format!("| {} | x |\n", "z".repeat(20_000)));
        for _ in 0..2_000 {
            src.push_str("| y | x |\n");
        }
        let start = std::time::Instant::now();
        let flat = flatten_lines(&src);
        let elapsed = start.elapsed();
        let total_len: usize = flat.iter().map(|l| l.text.len()).sum();
        assert!(
            total_len < 1_000_000,
            "expected bounded output, got {total_len} bytes from {} lines",
            flat.len()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "took {elapsed:?}"
        );
    }

    #[test]
    fn an_indented_quote_inside_a_list_item_keeps_both_its_marker_and_the_blank_line() {
        let src = "- a\n\n  > q";
        assert_eq!(flatten(src), "● a\n\n  ▌ q");
    }

    #[test]
    fn a_quote_after_a_paragraph_keeps_exactly_one_blank_line() {
        let src = "before\n\n> q";
        assert_eq!(flatten(src), "before\n\n▌ q");
    }

    #[test]
    fn a_quotes_second_paragraph_still_gets_its_own_marker() {
        let src = "> a\n>\n> b";
        assert_eq!(flatten(src), "▌ a\n▌ b");
    }

    #[test]
    fn a_nested_quote_doubles_its_marker_on_its_own_line() {
        let src = "> a\n>\n> > b";
        assert_eq!(flatten(src), "▌ a\n▌▌ b");
    }

    #[test]
    fn a_list_inside_a_quote_marks_every_items_line() {
        let src = "> - a\n> - b";
        assert_eq!(flatten(src), "▌ ● a\n▌ ● b");
    }

    #[test]
    fn bidi_overrides_and_zero_width_spaces_are_escaped_everywhere_in_a_reply() {
        let bad = "\u{202E}\u{200B}";
        for src in [
            format!("before {bad} after"),
            format!("| a |\n| --- |\n| {bad} |"),
            format!("see `{bad}` here"),
            format!("```\n{bad}\n```"),
        ] {
            let flat = flatten(&src);
            assert!(
                flat.contains("<U+202E>") && flat.contains("<U+200B>"),
                "expected both escapes in {flat:?} for {src:?}"
            );
            assert!(
                !flat.contains('\u{202E}') && !flat.contains('\u{200B}'),
                "a raw invisible character survived in {flat:?} for {src:?}"
            );
        }
    }

    #[test]
    fn a_family_emoji_joined_by_zero_width_joiners_stays_intact() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let src = format!("a family: {family}");
        assert_eq!(flatten(&src), src);
    }

    #[test]
    fn a_heading_first_in_a_quote_gets_its_marker_and_one_blank_line() {
        let src = "before\n\n> # Heading";
        assert_eq!(flatten(src), "before\n\n▌ Heading");
    }

    #[test]
    fn a_heading_after_a_paragraph_in_a_quote_gets_its_marker() {
        let src = "> p\n>\n> # Heading";
        assert_eq!(flatten(src), "▌ p\n▌ Heading");
    }

    #[test]
    fn a_fence_first_in_a_quote_gets_its_marker_and_one_blank_line() {
        let src = "before\n\n> ```\n> code\n> ```";
        assert_eq!(flatten(src), "before\n\n▌ code");
    }

    #[test]
    fn a_fence_after_a_paragraph_in_a_quote_gets_its_marker() {
        let src = "> p\n>\n> ```\n> code\n> ```";
        assert_eq!(flatten(src), "▌ p\n▌ code");
    }

    #[test]
    fn a_table_first_in_a_quote_gets_its_marker_on_every_row_and_one_blank_line() {
        let plain = flatten("| a |\n| --- |\n| 1 |");
        let quoted: Vec<String> = plain.lines().map(|l| format!("▌ {l}")).collect();
        let src = "before\n\n> | a |\n> | --- |\n> | 1 |";
        assert_eq!(flatten(src), format!("before\n\n{}", quoted.join("\n")));
    }

    #[test]
    fn a_table_after_a_paragraph_in_a_quote_gets_its_marker_on_every_row() {
        let plain = flatten("| a |\n| --- |\n| 1 |");
        let quoted: Vec<String> = plain.lines().map(|l| format!("▌ {l}")).collect();
        let src = "> p\n>\n> | a |\n> | --- |\n> | 1 |";
        assert_eq!(flatten(src), format!("▌ p\n{}", quoted.join("\n")));
    }

    #[test]
    fn a_nested_quote_first_in_a_quote_gets_both_markers_and_one_blank_line() {
        let src = "before\n\n> > nested";
        assert_eq!(flatten(src), "before\n\n▌▌ nested");
    }

    #[test]
    fn a_quote_inside_a_list_marks_any_block_kind_it_holds() {
        // A heading, like a fence, a table or a rule, never tracks a list's own indentation
        // the way a paragraph or an item does, so this stays `"▌ Heading"`, unindented,
        // exactly as an unquoted heading in the same spot would be.
        let src = "- a\n\n  > # Heading";
        assert_eq!(flatten(src), "● a\n\n▌ Heading");
    }

    #[test]
    fn a_quoted_fence_keeps_its_code_colours_after_the_marker() {
        let flat = flatten_lines("> ```rust\n> fn main() {}\n> ```");
        assert_eq!(flat.len(), 1);
        assert!(flat[0].text.starts_with("▌ fn main"));
        match &flat[0].paint {
            Paint::Code { start, line } => {
                assert_eq!(*start, "▌ ".len());
                assert_eq!(format!("{line:?}"), "CodeLine(0)");
            }
            other => panic!("expected code paint, got {other:?}"),
        }
    }

    // A quoted code block's own lines arrive as more than one `Event::Text` (`pulldown_cmark`
    // must stop to skip each line's own `>`), so each line's marker is tracked across
    // multiple text events, excluded from the byte range `code` (the syntax highlighter)
    // sees.

    #[test]
    fn a_three_line_quoted_fence_marks_every_line_and_keeps_its_colours() {
        let src = "> ```rust\n> fn a() {}\n> fn b() {}\n> fn c() {}\n> ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(flatten(src), "▌ fn a() {}\n▌ fn b() {}\n▌ fn c() {}");
        assert_eq!(flat.len(), 3);
        let marker_len = "▌ ".len();
        for (i, name) in ["fn a", "fn b", "fn c"].into_iter().enumerate() {
            assert!(
                flat[i].text.starts_with("▌ "),
                "line {i}: {:?}",
                flat[i].text
            );
            assert!(flat[i].text.contains(name), "line {i}: {:?}", flat[i].text);
            match &flat[i].paint {
                Paint::Code { start, line } => {
                    assert_eq!(*start, marker_len, "line {i}");
                    assert_eq!(format!("{line:?}"), format!("CodeLine({i})"), "line {i}");
                }
                other => panic!("line {i}: expected code paint, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_quoted_fence_with_a_blank_middle_line_marks_it_too() {
        let src = "> ```rust\n> fn a() {}\n>\n> fn b() {}\n> ```";
        let marker = "▌ ";
        let expected = format!("▌ fn a() {{}}\n{marker}\n▌ fn b() {{}}");
        assert_eq!(flatten(src), expected);
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(flat.len(), 3);
        assert_eq!(flat[1].text, marker);
        match &flat[1].paint {
            Paint::Code { start, line } => {
                assert_eq!(*start, marker.len());
                assert_eq!(format!("{line:?}"), "CodeLine(1)");
            }
            other => panic!("expected the blank middle line to still be code, got {other:?}"),
        }
        assert_eq!(code_line_debug(&flat, "fn a"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "fn b"), "CodeLine(2)");
    }

    #[test]
    fn an_unfinished_quoted_fence_marks_every_line_and_does_not_panic() {
        let src = "> ```rust\n> fn a() {}\n> let x = 1;";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(flatten(src), "▌ fn a() {}\n▌ let x = 1;");
        assert_eq!(code_line_debug(&flat, "fn a"), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "let x"), "CodeLine(1)");
    }

    #[test]
    fn a_multi_line_fence_in_a_nested_quote_gets_every_line_doubly_marked() {
        let src = "> > ```rust\n> > fn a() {}\n> > fn b() {}\n> > ```";
        assert_eq!(flatten(src), "▌▌ fn a() {}\n▌▌ fn b() {}");
    }

    #[test]
    fn a_multi_line_fence_in_a_quote_inside_a_list_gets_every_line_marked() {
        let src = "- a\n\n  > ```rust\n  > fn a() {}\n  > fn b() {}\n  > ```";
        assert_eq!(flatten(src), "● a\n\n▌ fn a() {}\n▌ fn b() {}");
    }

    #[test]
    fn a_quoted_fence_with_a_blank_first_line_does_not_stall_later_code_blocks() {
        let src = "> ```rust\n>\n> fn a() {}\n> ```\n\n```rust\nfn b() {}\n```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        let marker = "▌ ";
        let blank = flat
            .iter()
            .position(|l| l.text == marker)
            .expect("expected the blank quoted first line");
        assert_eq!(code_line_debug_at(&flat, blank), "CodeLine(0)");
        assert_eq!(code_line_debug(&flat, "fn a"), "CodeLine(1)");
        assert_eq!(code_line_debug(&flat, "fn b"), "CodeLine(0)");
    }

    #[test]
    fn a_quoted_fence_with_only_blank_lines_does_not_stall_later_code_blocks() {
        let src = "> ```text\n>\n>\n> ```\n\n```rust\nfn b() {}\n```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        let marker = "▌ ";
        let blanks: Vec<usize> = flat
            .iter()
            .enumerate()
            .filter(|(_, l)| l.text == marker)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            blanks.len(),
            2,
            "expected two blank quoted lines, got {blanks:?}"
        );
        assert_eq!(code_line_debug_at(&flat, blanks[0]), "CodeLine(0)");
        assert_eq!(code_line_debug_at(&flat, blanks[1]), "CodeLine(1)");
        assert_eq!(code_line_debug(&flat, "fn b"), "CodeLine(0)");
    }

    #[test]
    fn a_quoted_fence_with_a_blank_last_line_does_not_stall_later_code_blocks() {
        let src = "> ```rust\n> fn a() {}\n>\n> ```\n\n```rust\nfn b() {}\n```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        let marker = "▌ ";
        assert_eq!(code_line_debug(&flat, "fn a"), "CodeLine(0)");
        let blank = flat
            .iter()
            .position(|l| l.text == marker)
            .expect("expected the blank quoted last line");
        assert_eq!(code_line_debug_at(&flat, blank), "CodeLine(1)");
        assert_eq!(code_line_debug(&flat, "fn b"), "CodeLine(0)");
    }

    #[test]
    fn a_quoted_blank_first_line_behaves_like_an_unquoted_one() {
        for (src, blank_text) in [
            ("```rust\n\nfn main() {}\n```", ""),
            ("> ```rust\n>\n> fn main() {}\n> ```", "▌ "),
        ] {
            let flat = flatten_lines(src);
            assert_eq!(joined(&flat), flatten(src));
            let blank = flat
                .iter()
                .position(|l| l.text == blank_text)
                .unwrap_or_else(|| panic!("expected a blank line {blank_text:?} in {src:?}"));
            assert_eq!(
                code_line_debug_at(&flat, blank),
                "CodeLine(0)",
                "src: {src:?}"
            );
            assert_eq!(
                code_line_debug(&flat, "fn main"),
                "CodeLine(1)",
                "src: {src:?}"
            );
        }
    }
}
