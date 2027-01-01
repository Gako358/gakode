use std::ops::Range;

use gakode_core::sanitize;
use gakode_highlight::{Code, CodeLine, Mark, ProseRole, UnifiedRow, code, prose_marks};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

use crate::slash;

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
    /// `text` (on the `FlatLine`) is `"  "` plus the raw diff line.
    Diff(UnifiedRow),
}

pub(crate) struct FlatLine {
    pub text: String,
    pub paint: Paint,
}

struct Block {
    range: Range<usize>,
    code: Option<Code>,
}

type FencedRanges = Vec<(Range<usize>, String)>;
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

/// Shared by `flatten` and `flatten_lines`: runs the markdown parser once and records the
/// output byte range of every fenced or indented code block (with its fence info string, empty
/// for an indented block) and every structural prose mark (headings, quotes, emphasis, links,
/// inline code, list markers), flattened from a style stack to flat, non-overlapping ranges,
/// alongside the same flattened text `flatten` has always produced.
fn flatten_raw(clean: &str) -> (String, FencedRanges, Structure) {
    let mut out = String::new();
    let mut fenced = Vec::new();
    let mut structure: Structure = Vec::new();
    let mut open_fence: Option<(usize, String)> = None;
    let mut stack: Vec<Mark> = Vec::new();
    let mut run_start = 0usize;
    for event in Parser::new(clean) {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                open_fence = Some((out.len(), info.to_string()));
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                open_fence = Some((out.len(), String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((start, info)) = open_fence.take() {
                    fenced.push((start..out.len(), info));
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
            Event::Text(t) => out.push_str(&t),
            Event::SoftBreak => out.push(' '),
            Event::HardBreak => out.push('\n'),
            Event::Start(Tag::Paragraph) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Event::End(TagEnd::Paragraph) => out.push('\n'),
            Event::Start(Tag::Heading { .. }) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Heading).inside(stack.last().copied()));
            }
            Event::End(TagEnd::Heading(_)) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
                out.push('\n');
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.push(Mark::new(ProseRole::Quote).inside(stack.last().copied()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                stack.pop();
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
            Event::Start(Tag::Item) => {
                flush_run(out.len(), &stack, &mut run_start, &mut structure);
                let start = out.len();
                out.push_str("- ");
                push_leaf(
                    start,
                    out.len(),
                    ProseRole::ListMarker,
                    &stack,
                    &mut structure,
                );
                run_start = out.len();
            }
            Event::End(TagEnd::Item) => out.push('\n'),
            _ => {}
        }
    }
    flush_run(out.len(), &stack, &mut run_start, &mut structure);
    (out, fenced, structure)
}

/// Flattens markdown assistant/user text to plain lines for the terminal transcript.
/// Control characters are removed first so nothing unsanitized reaches the screen.
pub fn flatten(src: &str) -> String {
    let clean = sanitize(src);
    let (out, _, _) = flatten_raw(&clean);
    out.trim_end().to_string()
}

/// Same flattened text as `flatten`, split into lines with paint metadata: the joined
/// `FlatLine::text` values (with `\n`) equal `flatten(src)` exactly.
pub(crate) fn flatten_lines(src: &str) -> Vec<FlatLine> {
    let clean = sanitize(src);
    let (out, fenced, structure) = flatten_raw(&clean);
    let trimmed_len = out.trim_end().len();
    let text = &out[..trimmed_len];

    let blocks = build_blocks(text, fenced);
    split_lines(text, &blocks, &structure)
}

/// An empty fence (no content, or entirely cut by `trim_end`) has `range.start >= end`;
/// dropping it here keeps it out of `split_lines`'s matching entirely, instead of it
/// wrongly claiming a byte position a following block also starts at.
fn build_blocks(text: &str, fenced: FencedRanges) -> Vec<Block> {
    fenced
        .into_iter()
        .filter_map(|(range, info)| {
            let end = range.end.min(text.len());
            if range.start >= end {
                return None;
            }
            let block_text = &text[range.start..end];
            Some(Block {
                range: range.start..end,
                code: code(&info, block_text),
            })
        })
        .collect()
}

/// Shifts a line-local `Paint`'s byte offsets by `by`, for text given a fixed prefix
/// (e.g. the `"> "` user marker) after `flatten_lines` already computed them.
pub(crate) fn shift_paint(paint: Paint, by: usize) -> Paint {
    match paint {
        Paint::Code { start, line } => Paint::Code {
            start: start + by,
            line,
        },
        Paint::Marks(marks) => Paint::Marks(
            marks
                .into_iter()
                .map(|(r, mark)| (r.start + by..r.end + by, mark))
                .collect(),
        ),
        other => other,
    }
}

/// Whether `span` (a line, possibly empty for a blank line) belongs to `block`. A non-empty
/// span uses ordinary interval overlap, so a fence glued to a preceding list item marker (the
/// span starts before `block.range.start`) still matches. A blank line is a single point: it
/// belongs to the block only when that point falls inside `[start, end)`, which includes a
/// blank first line (`span.start == block.range.start`) but excludes a blank line that merely
/// follows the block at `block.range.end`.
fn span_in_block(block: &Block, span: &Range<usize>) -> bool {
    if span.start == span.end {
        block.range.start <= span.start && span.start < block.range.end
    } else {
        block.range.start < span.end && block.range.end > span.start
    }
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

    // `spans`, `blocks` and `structure` are all already sorted by byte position, so one
    // forward pass with two cursors (one per structure) classifies every line in O(lines +
    // blocks + structure marks) total: `block_idx` only advances once a block's range ends at
    // or before the current span, and `block_line` (replacing a from-scratch newline count) is
    // reset to 0 exactly then, so it still numbers each block's lines 0, 1, 2, ... in order.
    // `structure_idx` only advances past marks that cannot reach any later line; the inner peek
    // loop below it does not advance it, so a mark crossing a line break stays available for
    // the next line.
    let mut lines = Vec::with_capacity(spans.len());
    let mut block_idx = 0usize;
    let mut block_line = 0usize;
    let mut block_started = false;
    let mut structure_idx = 0usize;
    for span in spans {
        while block_idx < blocks.len() && blocks[block_idx].range.end <= span.start {
            block_idx += 1;
            block_started = false;
        }
        let line_text = text[span.clone()].to_string();
        let mut paint = Paint::Plain;
        if block_idx < blocks.len() && span_in_block(&blocks[block_idx], &span) {
            let block = &blocks[block_idx];
            if !block_started {
                // A block glued to preceding text (no separating newline, e.g. right after a
                // list item marker) can start with a blank line whose own newline is swallowed
                // as the separator for that preceding line instead of becoming its own span.
                // That can skip at most one of the block's lines here, never more: every later
                // line, blank or not, does get its own span once this first gap is past.
                block_line = usize::from(block.range.start < span.start);
                block_started = true;
            }
            if let Some(doc) = &block.code {
                let start = block.range.start.max(span.start) - span.start;
                paint = Paint::Code {
                    start,
                    line: doc.line(block_line),
                };
            }
            block_line += 1;
        } else {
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
                assert_eq!(&flat[0].text[marks[0].0.clone()], "- ");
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
    fn highlight_chat_block_glued_to_a_preceding_marker_gets_start_and_index_zero() {
        let flat = flatten_lines("- ```rust\n  fn main() {}\n  ```");
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Code { start, line } => {
                assert_eq!(*start, 2);
                assert_eq!(format!("{line:?}"), "CodeLine(0)");
            }
            other => panic!("expected code paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_block_glued_to_text_in_a_tight_item_without_a_blank_first_line() {
        let flat = flatten_lines("- Example:\n  ```rust\n  fn main() {}\n  ```");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(0)");
    }

    #[test]
    fn highlight_chat_blank_first_line_glued_to_a_marker_does_not_shift_the_index() {
        let src = "- ```rust\n\n  // c\n  fn main() {}\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(code_line_debug(&flat, "// c"), "CodeLine(1)");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(2)");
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
    fn highlight_chat_several_blank_first_lines_glued_to_a_marker_skip_only_one_index() {
        let src = "- ```rust\n\n\n  // c\n  fn main() {}\n  ```";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(code_line_debug(&flat, "// c"), "CodeLine(2)");
        assert_eq!(code_line_debug(&flat, "fn main"), "CodeLine(3)");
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
    fn highlight_chat_empty_fence_sharing_a_line_with_inline_code_stays_inline() {
        let src = "- ```\n  ```\n  `x`";
        let flat = flatten_lines(src);
        assert_eq!(joined(&flat), flatten(src));
        assert_eq!(flat.len(), 1);
        match &flat[0].paint {
            Paint::Marks(marks) => {
                // The list marker ("- ") and the inline code ("x") each get their own mark.
                assert_eq!(marks.len(), 2);
                let code = marks
                    .iter()
                    .find(|(_, mark)| mark.role == ProseRole::InlineCode)
                    .expect("expected an inline code mark");
                assert_eq!(&flat[0].text[code.0.clone()], "x");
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
        let blanks: Vec<_> = flat.iter().filter(|l| l.text.is_empty()).collect();
        assert_eq!(blanks.len(), 2);
        assert_eq!(
            format!("{:?}", blanks[0].paint),
            "Code { start: 0, line: CodeLine(0) }"
        );
        assert_eq!(
            format!("{:?}", blanks[1].paint),
            "Code { start: 0, line: CodeLine(1) }"
        );
    }

    #[test]
    fn highlight_chat_split_lines_handles_an_empty_block_without_panicking() {
        let text = "a\nb";
        let blocks = vec![Block {
            range: 1..1,
            code: None,
        }];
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
            // flattened lines); without it, consecutive lines join into one soft-wrapped
            // paragraph.
            src.push_str("see `a` here\n\n");
        }
        let start = std::time::Instant::now();
        let flat = flatten_lines(&src);
        let elapsed = start.elapsed();
        assert_eq!(flat.len(), 20_000);
        assert!(matches!(&flat[0].paint, Paint::Marks(m) if m.len() == 1));
        assert!(matches!(&flat[19_999].paint, Paint::Marks(m) if m.len() == 1));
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
                assert_eq!(*start, 2);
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
        let clean = sanitize(src);
        let (out, fenced, _inline) = flatten_raw(&clean);
        let text = out[..out.trim_end().len()].to_string();
        let blocks = build_blocks(&text, fenced);
        line_spans(&text)
            .into_iter()
            .map(|span| {
                let block = blocks.iter().find(|b| {
                    if span.start == span.end {
                        b.range.start <= span.start && span.start < b.range.end
                    } else {
                        b.range.start < span.end && b.range.end > span.start
                    }
                })?;
                block.code.as_ref()?;
                let start = block.range.start.max(span.start) - span.start;
                let index = if span.start <= block.range.start {
                    0
                } else {
                    text[block.range.start..span.start]
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count()
                };
                Some((start, index))
            })
            .collect()
    }

    #[derive(Clone, Copy)]
    enum DiffContext {
        Top,
        ListMarker,
        ListText,
        ListTextInline,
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
            DiffContext::ListTextInline => {
                lines.push("- Example: `y`".to_string());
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
            DiffContext::ListTextInline,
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
            checked >= 500,
            "expected at least 500 generated messages, got {checked}"
        );
    }
}
