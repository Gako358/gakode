use gakode_git::{DiffLine, FileDiff, LineKind};

use crate::service::{Code, CodeLine};

const DIFF_LINE_LIMIT: usize = 20_000;

#[derive(Clone, Debug, Default)]
pub struct DiffHighlight {
    // files > hunks > lines: Option<CodeLine>
    files: Vec<Vec<Vec<Option<CodeLine>>>>,
}

impl DiffHighlight {
    pub fn new(files: &[FileDiff]) -> Self {
        let mut total = 0usize;
        let files = files
            .iter()
            .map(|file| {
                let path = file
                    .new_path
                    .as_deref()
                    .or(file.old_path.as_deref())
                    .unwrap_or_default();
                file.hunks
                    .iter()
                    .map(|hunk| hunk_codes(path, &hunk.lines, &mut total))
                    .collect()
            })
            .collect();
        DiffHighlight { files }
    }

    pub fn line(&self, file: usize, hunk: usize, line: usize) -> Option<&CodeLine> {
        self.files.get(file)?.get(hunk)?.get(line)?.as_ref()
    }
}

fn hunk_codes(path: &str, lines: &[DiffLine], total: &mut usize) -> Vec<Option<CodeLine>> {
    let kinds: Vec<Option<LineKind>> = lines.iter().map(|line| Some(line.kind)).collect();
    let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    hunk_codes_for(path, &kinds, &texts, total)
}

/// Shared by `hunk_codes` and `hunk_rows`: splits `texts` into the old (context + removed) and
/// new (context + added) documents for one hunk, under the running diff-wide line limit. A hunk
/// is only parsed when the total *including* it stays at or under the limit, so the limit can
/// never be exceeded by a hunk that starts below it.
fn hunk_codes_for(
    path: &str,
    kinds: &[Option<LineKind>],
    texts: &[&str],
    total: &mut usize,
) -> Vec<Option<CodeLine>> {
    let within_limit = *total + kinds.len() <= DIFF_LINE_LIMIT;
    *total += kinds.len();

    let mut old_texts: Vec<&str> = Vec::new();
    let mut new_texts: Vec<&str> = Vec::new();
    let mut old_pos: Vec<Option<usize>> = Vec::with_capacity(kinds.len());
    let mut new_pos: Vec<Option<usize>> = Vec::with_capacity(kinds.len());

    for (kind, text) in kinds.iter().zip(texts) {
        let (old, new) = match kind {
            Some(LineKind::Context) => {
                old_texts.push(text);
                new_texts.push(text);
                (Some(old_texts.len() - 1), Some(new_texts.len() - 1))
            }
            Some(LineKind::Removed) => {
                old_texts.push(text);
                (Some(old_texts.len() - 1), None)
            }
            Some(LineKind::Added) => {
                new_texts.push(text);
                (None, Some(new_texts.len() - 1))
            }
            Some(LineKind::NoNewline) | None => (None, None),
        };
        old_pos.push(old);
        new_pos.push(new);
    }

    let (old_doc, new_doc) = if within_limit {
        (
            Code::for_path(path, &old_texts.join("\n")),
            Code::for_path(path, &new_texts.join("\n")),
        )
    } else {
        (None, None)
    };

    kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| match kind {
            Some(LineKind::Removed) => old_pos[i].and_then(|p| old_doc.as_ref().map(|d| d.line(p))),
            Some(LineKind::Context) | Some(LineKind::Added) => {
                new_pos[i].and_then(|p| new_doc.as_ref().map(|d| d.line(p)))
            }
            _ => None,
        })
        .collect()
}

/// `kind` is None for ---, +++, @@ and other header lines.
#[derive(Clone, Debug, PartialEq)]
pub struct UnifiedRow {
    pub kind: Option<LineKind>,
    pub code: Option<CodeLine>,
}

/// Returns exactly one row per input line.
pub fn unified_rows(path: &str, lines: &[String]) -> Vec<UnifiedRow> {
    let mut rows = Vec::with_capacity(lines.len());
    let mut total = 0usize;
    let mut i = 0usize;
    while i < lines.len() {
        if is_boundary(i, &lines[i]) {
            rows.push(UnifiedRow {
                kind: None,
                code: None,
            });
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && !is_boundary(i, &lines[i]) {
            i += 1;
        }
        rows.extend(hunk_rows(path, &lines[start..i], &mut total));
    }
    rows
}

fn is_boundary(index: usize, raw: &str) -> bool {
    (index == 0 && raw.starts_with("--- "))
        || (index == 1 && raw.starts_with("+++ "))
        || raw.starts_with("@@ ")
}

fn classify_content(raw: &str) -> Option<LineKind> {
    if raw.starts_with('\\') {
        Some(LineKind::NoNewline)
    } else if raw.starts_with('+') {
        Some(LineKind::Added)
    } else if raw.starts_with('-') {
        Some(LineKind::Removed)
    } else if raw.is_empty() || raw.starts_with(' ') {
        Some(LineKind::Context)
    } else {
        None
    }
}

fn hunk_rows(path: &str, raw_lines: &[String], total: &mut usize) -> Vec<UnifiedRow> {
    let kinds: Vec<Option<LineKind>> = raw_lines.iter().map(|raw| classify_content(raw)).collect();
    let texts: Vec<&str> = raw_lines
        .iter()
        .zip(&kinds)
        .map(|(raw, kind)| match kind {
            Some(LineKind::Context) => raw.strip_prefix(' ').unwrap_or(raw.as_str()),
            Some(LineKind::Removed) | Some(LineKind::Added) => &raw[1..],
            Some(LineKind::NoNewline) | None => raw.as_str(),
        })
        .collect();

    let codes = hunk_codes_for(path, &kinds, &texts, total);
    kinds
        .into_iter()
        .zip(codes)
        .map(|(kind, code)| UnifiedRow { kind, code })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_git::Hunk;

    fn file_diff(path: &str, hunks: Vec<Hunk>) -> FileDiff {
        FileDiff {
            old_path: Some(path.to_string()),
            new_path: Some(path.to_string()),
            header: Vec::new(),
            binary: false,
            hunks,
        }
    }

    #[test]
    fn highlight_diff_block_comment_on_removed_side_does_not_colour_added_side() {
        let hunk = Hunk {
            header: "@@ -1 +1 @@".into(),
            lines: vec![
                DiffLine {
                    kind: LineKind::Removed,
                    old: Some(1),
                    new: None,
                    text: "/* leaked".into(),
                },
                DiffLine {
                    kind: LineKind::Added,
                    old: None,
                    new: Some(1),
                    text: "fn foo() {}".into(),
                },
            ],
        };
        let highlight = DiffHighlight::new(&[file_diff("a.rs", vec![hunk])]);
        crate::settle();
        let added = highlight.line(0, 0, 1).expect("added code line");
        let runs = added.runs();
        assert!(
            runs.iter()
                .any(|r| r.class != crate::syntax::Class::Comment),
            "the added line must not be swallowed by the removed side's open comment"
        );
    }

    #[test]
    fn highlight_diff_unified_rows_headerless_diff() {
        let lines = vec!["+added".to_string(), "-removed".to_string()];
        let rows = unified_rows("a.rs", &lines);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, Some(LineKind::Added));
        assert_eq!(rows[1].kind, Some(LineKind::Removed));
    }

    #[test]
    fn highlight_diff_unified_rows_removed_line_keeps_extra_dash() {
        let lines = vec!["@@ -1,2 +1,1 @@".to_string(), "-- x".to_string()];
        let rows = unified_rows("a.rs", &lines);
        assert_eq!(rows[0].kind, None);
        assert_eq!(rows[1].kind, Some(LineKind::Removed));
        let theme = gakode_tui::Theme::default();
        let line = crate::render::unified_line("", "-- x", &rows[1], &theme);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "-- x");
    }

    #[test]
    fn highlight_diff_hunks_past_the_limit_keep_tint_and_sign() {
        fn context_hunk(lines: usize) -> Hunk {
            Hunk {
                header: "@@ chunk @@".into(),
                lines: (0..lines)
                    .map(|_| DiffLine {
                        kind: LineKind::Context,
                        old: Some(1),
                        new: Some(1),
                        text: "x".into(),
                    })
                    .collect(),
            }
        }

        // Five 4,000-line hunks, each under the 5,000-line document limit, total exactly
        // 20,000: the diff-wide limit, not the document limit, must be what stops parsing.
        let mut hunks: Vec<Hunk> = (0..5).map(|_| context_hunk(4_000)).collect();
        hunks.push(Hunk {
            header: "@@ -1 +1 @@".into(),
            lines: vec![DiffLine {
                kind: LineKind::Added,
                old: None,
                new: Some(1),
                text: "late".into(),
            }],
        });

        let highlight = DiffHighlight::new(&[file_diff("a.rs", hunks)]);
        assert!(
            highlight.line(0, 4, 0).is_some(),
            "the hunk ending exactly at the 20,000-line limit still has code"
        );
        assert!(
            highlight.line(0, 5, 0).is_none(),
            "the hunk that pushes the running total past the limit has none"
        );

        let theme = gakode_tui::Theme::default();
        let rendered = crate::render::diff_line(
            "  ",
            LineKind::Added,
            "late",
            highlight.line(0, 5, 0),
            &theme,
        );
        let text: String = rendered.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "  +late");
        assert!(
            rendered
                .spans
                .iter()
                .all(|s| s.style.bg == Some(theme.diff_added_bg)),
            "every span, including the prefix and sign, keeps the tint"
        );
    }

    #[test]
    fn highlight_diff_unified_rows_hunks_past_the_limit_keep_tint_and_sign() {
        // Five "@@" hunks of 4,000 context lines each, under the 5,000-line document limit,
        // total exactly 20,000.
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..5 {
            lines.push("@@ chunk @@".to_string());
            lines.extend((0..4_000).map(|_| " x".to_string()));
        }
        let last_context_idx = lines.len() - 1;
        lines.push("@@ -1 +1 @@".to_string());
        lines.push("+late".to_string());
        let added_idx = lines.len() - 1;

        let rows = unified_rows("a.rs", &lines);
        assert!(
            rows[last_context_idx].code.is_some(),
            "the hunk ending exactly at the 20,000-line limit still has code"
        );
        assert_eq!(rows[added_idx].kind, Some(LineKind::Added));
        assert!(
            rows[added_idx].code.is_none(),
            "the hunk that pushes the running total past the limit has none"
        );

        let theme = gakode_tui::Theme::default();
        let rendered = crate::render::unified_line("  ", "+late", &rows[added_idx], &theme);
        let text: String = rendered.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "  +late");
        assert!(
            rendered
                .spans
                .iter()
                .all(|s| s.style.bg == Some(theme.diff_added_bg)),
            "every span, including the prefix and sign, keeps the tint"
        );
    }
}
