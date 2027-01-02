use std::ops::Range;

use gakode_tui::Theme;
use ratatui::style::{Color, Modifier};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProseRole {
    Heading,
    Strong,
    Emphasis,
    Link,
    InlineCode,
    Quote,
    ListMarker,
    QuotedString,
    Path,
    Number,
    Command,
    Dim,
}

impl ProseRole {
    pub fn color(self, theme: &Theme) -> Color {
        match self {
            ProseRole::Heading => theme.heading,
            ProseRole::Strong => theme.strong,
            ProseRole::Emphasis => theme.emphasis,
            ProseRole::Link => theme.link,
            ProseRole::InlineCode => theme.inline_code,
            ProseRole::Quote => theme.quote,
            ProseRole::ListMarker => theme.list_marker,
            ProseRole::QuotedString => theme.quoted_string,
            ProseRole::Path => theme.path,
            ProseRole::Number => theme.prose_number,
            ProseRole::Command => theme.command,
            ProseRole::Dim => theme.muted,
        }
    }

    /// Precedence, low to high. Quote outranks the roles below it so a quoted line keeps one
    /// colour, but not the roles above it (a quoted heading, link or code span keeps its own).
    fn rank(self) -> u8 {
        match self {
            ProseRole::Strong | ProseRole::Emphasis => 1,
            ProseRole::QuotedString | ProseRole::Path | ProseRole::Number | ProseRole::Command => 2,
            ProseRole::Quote => 3,
            ProseRole::Heading => 4,
            ProseRole::Link => 5,
            ProseRole::InlineCode | ProseRole::ListMarker => 6,
            ProseRole::Dim => 7,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub role: ProseRole,
    pub modifier: Modifier,
}

impl Mark {
    pub fn new(role: ProseRole) -> Self {
        let modifier = match role {
            ProseRole::Heading | ProseRole::Strong => Modifier::BOLD,
            ProseRole::Emphasis => Modifier::ITALIC,
            ProseRole::Link => Modifier::UNDERLINED,
            _ => Modifier::empty(),
        };
        Mark { role, modifier }
    }

    /// Combines `self` (the inner mark) with the mark of an enclosing range.
    /// The higher-precedence role wins; ties keep the inner role. Modifiers
    /// always combine.
    pub fn inside(self, outer: Option<Mark>) -> Mark {
        let Some(outer) = outer else { return self };
        let role = if self.role.rank() >= outer.role.rank() {
            self.role
        } else {
            outer.role
        };
        Mark {
            role,
            modifier: self.modifier | outer.modifier,
        }
    }
}

const LEADING_TRIM: &[char] = &['(', '[', '{', '<', '"', '\'', '\u{201C}', '\u{00AB}', '@'];
const TRAILING_TRIM: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '"', '\'', '\u{201D}', '\u{00BB}',
];
const QUOTE_TRIM: &[char] = &['"', '\'', '\u{201C}', '\u{201D}', '\u{00AB}', '\u{00BB}'];

/// A quote right after a digit is a unit mark (`5" disk`), unless the word
/// also has an opening quote.
fn trim_bounds(word: &str) -> (usize, usize) {
    let start = word.len() - word.trim_start_matches(LEADING_TRIM).len();
    let quoted = word[..start].contains(QUOTE_TRIM);
    let mut end = word.len();
    while let Some(ch) = word[start..end].chars().next_back() {
        let before = end - ch.len_utf8();
        let unit_mark = !quoted
            && QUOTE_TRIM.contains(&ch)
            && word[start..before].ends_with(|c: char| c.is_ascii_digit());
        if !TRAILING_TRIM.contains(&ch) || unit_mark {
            break;
        }
        end = before;
    }
    (start, end)
}

fn is_number(s: &str) -> bool {
    let mut chars = s.chars().peekable();
    if matches!(chars.peek(), Some('+') | Some('-')) {
        chars.next();
    }
    let mut has_digit = false;
    while matches!(chars.peek(), Some(c) if c.is_ascii_digit()) {
        chars.next();
        has_digit = true;
    }
    if !has_digit {
        return false;
    }
    while let Some('.') | Some(',') | Some('_') = chars.peek() {
        chars.next();
        let mut group_has_digit = false;
        while matches!(chars.peek(), Some(c) if c.is_ascii_digit()) {
            chars.next();
            group_has_digit = true;
        }
        if !group_has_digit {
            return false;
        }
    }
    if matches!(chars.peek(), Some('%')) {
        chars.next();
    }
    chars.next().is_none()
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@' | '~' | '#')
}

/// Strips an optional trailing `:line` or `:line:col` suffix.
fn strip_line_col(s: &str) -> &str {
    let mut core = s;
    let mut stripped_once = false;
    while let Some(idx) = core.rfind(':') {
        let digits = &core[idx + 1..];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        core = &core[..idx];
        if stripped_once {
            break;
        }
        stripped_once = true;
    }
    core
}

fn has_extension_last_part(core: &str) -> bool {
    if !core.contains('/') {
        return false;
    }
    let last = core.rsplit('/').next().unwrap_or("");
    last.char_indices().any(|(i, c)| {
        c == '.'
            && last[i + c.len_utf8()..]
                .chars()
                .next()
                .is_some_and(char::is_alphabetic)
    })
}

fn ends_with_slash_min_len(core: &str) -> bool {
    if !core.ends_with('/') {
        return false;
    }
    core[..core.len() - 1].chars().count() >= 2
}

fn has_three_parts_with_separator(core: &str) -> bool {
    let parts: Vec<&str> = core.split('/').collect();
    parts.len() >= 3 && parts.iter().any(|p| p.contains(['.', '_', '-']))
}

fn is_path(s: &str) -> bool {
    let core = strip_line_col(s);
    if core.is_empty() || !core.chars().all(is_path_char) {
        return false;
    }
    let mut chars = core.chars();
    let starts_with_root = chars.next() == Some('/')
        && matches!(chars.next(), Some(c) if c.is_alphabetic() || c == '.' || c == '_');
    starts_with_root
        || core.starts_with("~/")
        || core.starts_with("./")
        || core.starts_with("../")
        || has_extension_last_part(core)
        || ends_with_slash_min_len(core)
        || has_three_parts_with_separator(core)
}

/// First match wins: a raw link, another URL scheme (nothing), a recognised
/// `/command`, a number, then a path.
fn classify(word: &str, is_command: &impl Fn(&str) -> bool) -> Option<ProseRole> {
    if word.starts_with("http://") || word.starts_with("https://") {
        Some(ProseRole::Link)
    } else if word.contains("://") {
        None
    } else if word.strip_prefix('/').is_some_and(is_command) {
        Some(ProseRole::Command)
    } else if is_number(word) {
        Some(ProseRole::Number)
    } else if is_path(word) {
        Some(ProseRole::Path)
    } else {
        None
    }
}

fn whitespace_words(segment: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, ch) in segment.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                out.push((s, &segment[s..i]));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        out.push((s, &segment[s..]));
    }
    out
}

fn scan_tokens(
    segment: &str,
    offset: usize,
    is_command: &impl Fn(&str) -> bool,
    found: &mut Vec<(Range<usize>, ProseRole)>,
) {
    for (local_start, word) in whitespace_words(segment) {
        let (t_start, t_end) = trim_bounds(word);
        if let Some(role) = classify(&word[t_start..t_end], is_command) {
            let base = offset + local_start;
            found.push((base + t_start..base + t_end, role));
        }
    }
}

const QUOTE_PAIRS: [(char, char); 3] = [
    ('"', '"'),
    ('\u{201C}', '\u{201D}'),
    ('\u{00AB}', '\u{00BB}'),
];

fn boundary_not_alnum(scan: &str, byte_pos: usize, backward: bool) -> bool {
    let c = if backward {
        scan[..byte_pos].chars().next_back()
    } else {
        scan[byte_pos..].chars().next()
    };
    !c.is_some_and(char::is_alphanumeric)
}

const MAX_QUOTE_CONTENT: usize = 240;

fn can_open(scan: &str, start: usize, content_start: usize) -> bool {
    boundary_not_alnum(scan, start, true) && !scan[content_start..].starts_with(char::is_whitespace)
}

fn can_close(scan: &str, content: Range<usize>, end: usize) -> bool {
    !content.is_empty()
        && content.len() <= MAX_QUOTE_CONTENT
        && !scan[content].ends_with(char::is_whitespace)
        && boundary_not_alnum(scan, end, false)
}

/// One left-to-right pass that keeps only the latest opener of each quote
/// kind, so unmatched openers never trigger a rescan. An outer quote replaces
/// the quotes found inside it.
fn scan_quotes(scan: &str) -> Vec<Range<usize>> {
    let mut quotes: Vec<Range<usize>> = Vec::new();
    let mut openers: [Option<usize>; QUOTE_PAIRS.len()] = [None; QUOTE_PAIRS.len()];

    for (i, ch) in scan.char_indices() {
        let end = i + ch.len_utf8();
        if let Some(kind) = QUOTE_PAIRS.iter().position(|(_, closer)| *closer == ch)
            && let Some(start) = openers[kind].take()
            && can_close(scan, start + QUOTE_PAIRS[kind].0.len_utf8()..i, end)
        {
            while quotes.last().is_some_and(|inner| inner.start > start) {
                quotes.pop();
            }
            quotes.push(start..end);
            for opener in &mut openers {
                opener.take_if(|opener| *opener > start);
            }
            continue;
        }
        if let Some(kind) = QUOTE_PAIRS.iter().position(|(opener, _)| *opener == ch)
            && can_open(scan, i, end)
        {
            openers[kind] = Some(i);
        }
    }
    quotes
}

fn scan_line(scan: &str, is_command: &impl Fn(&str) -> bool) -> Vec<(Range<usize>, ProseRole)> {
    let mut found = Vec::new();
    let mut gap_start = 0usize;
    for quote in scan_quotes(scan) {
        scan_tokens(
            &scan[gap_start..quote.start],
            gap_start,
            is_command,
            &mut found,
        );
        gap_start = quote.end;
        found.push((quote, ProseRole::QuotedString));
    }
    scan_tokens(&scan[gap_start..], gap_start, is_command, &mut found);
    found
}

fn redact_inline_code(line: &str, structure: &[(Range<usize>, Mark)]) -> String {
    let mut bytes = line.as_bytes().to_vec();
    for (range, mark) in structure {
        if mark.role == ProseRole::InlineCode {
            for b in &mut bytes[range.clone()] {
                *b = b'x';
            }
        }
    }
    String::from_utf8(bytes).expect("redaction only replaces bytes with ascii 'x'")
}

fn boundary_at(
    pos: usize,
    structure: &[(Range<usize>, Mark)],
    si: usize,
    found: &[(Range<usize>, ProseRole)],
    fi: usize,
    len: usize,
) -> usize {
    let mut next = len;
    if let Some((r, _)) = structure.get(si) {
        next = next.min(if r.start > pos { r.start } else { r.end });
    }
    if let Some((r, _)) = found.get(fi) {
        next = next.min(if r.start > pos { r.start } else { r.end });
    }
    next
}

/// Merges the scanner's token/quote finds with the caller's structure marks
/// into a flat, sorted, non-overlapping result, combining overlapping
/// ranges with `Mark::inside` and coalescing runs that end up identical.
fn merge(
    len: usize,
    structure: &[(Range<usize>, Mark)],
    found: &[(Range<usize>, ProseRole)],
) -> Vec<(Range<usize>, Mark)> {
    let mut out: Vec<(Range<usize>, Mark)> = Vec::new();
    let mut si = 0usize;
    let mut fi = 0usize;
    let mut pos = 0usize;

    while pos < len {
        while si < structure.len() && structure[si].0.end <= pos {
            si += 1;
        }
        let struct_here = structure
            .get(si)
            .filter(|(r, _)| r.start <= pos && pos < r.end);
        while fi < found.len() && found[fi].0.end <= pos {
            fi += 1;
        }
        let found_here = found.get(fi).filter(|(r, _)| r.start <= pos && pos < r.end);

        let next = boundary_at(pos, structure, si, found, fi, len);
        let mark = match (struct_here, found_here) {
            (Some((_, outer)), Some((_, role))) => Some(Mark::new(*role).inside(Some(*outer))),
            (Some((_, outer)), None) => Some(*outer),
            (None, Some((_, role))) => Some(Mark::new(*role)),
            (None, None) => None,
        };

        if let Some(mark) = mark {
            match out.last_mut() {
                Some(last) if last.0.end == pos && last.1 == mark => {
                    last.0.end = next;
                }
                _ => out.push((pos..next, mark)),
            }
        }
        pos = next;
    }
    out
}

/// Finds quoted strings, paths, numbers and `/commands` in `line` and
/// combines them with `structure` (the caller's flat, sorted,
/// non-overlapping marks for that line).
/// `is_command` is given a `/name`'s name without the leading `/`.
pub fn prose_marks(
    line: &str,
    structure: &[(Range<usize>, Mark)],
    is_command: impl Fn(&str) -> bool,
) -> Vec<(Range<usize>, Mark)> {
    let scan = redact_inline_code(line, structure);
    let found = scan_line(&scan, &is_command);
    merge(line.len(), structure, &found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none_command(_: &str) -> bool {
        false
    }

    fn marks(line: &str) -> Vec<(Range<usize>, Mark)> {
        prose_marks(line, &[], none_command)
    }

    #[test]
    fn prose_slash_fractions_and_abbreviations_get_no_marks() {
        for line in [
            "and/or",
            "1/2",
            "24/7",
            "n/a",
            "w/",
            "don't",
            "v1.2",
            "5\" disk",
            "origin/main",
        ] {
            assert_eq!(marks(line), vec![], "line: {line}");
        }
    }

    #[test]
    fn prose_numbers_are_recognised_without_a_trailing_sentence_dot() {
        let result = marks("3.14.");
        assert_eq!(result, vec![(0..4, Mark::new(ProseRole::Number))]);

        assert_eq!(marks("50%"), vec![(0..3, Mark::new(ProseRole::Number))]);
        assert_eq!(marks("1,000"), vec![(0..5, Mark::new(ProseRole::Number))]);
    }

    #[test]
    fn prose_path_with_a_line_and_column_suffix_keeps_the_trailing_comma_out() {
        let line = "src/a.rs:12,";
        assert_eq!(marks(line), vec![(0..11, Mark::new(ProseRole::Path))]);
        assert_eq!(&line[0..11], "src/a.rs:12");
    }

    #[test]
    fn prose_bare_paths_are_recognised() {
        assert_eq!(marks("/tmp"), vec![(0..4, Mark::new(ProseRole::Path))]);
        assert_eq!(
            marks("crates/gakode-tui/src"),
            vec![(0..21, Mark::new(ProseRole::Path))]
        );
    }

    #[test]
    fn prose_command_must_be_the_whole_word() {
        let is_command = |name: &str| name == "stop" || name == "new";
        for (line, role, len) in [
            ("/stop.", ProseRole::Command, 5),
            ("/stop/x", ProseRole::Path, 7),
            ("/new.txt", ProseRole::Path, 8),
        ] {
            assert_eq!(
                prose_marks(line, &[], is_command),
                vec![(0..len, Mark::new(role))],
                "line: {line}"
            );
        }
    }

    #[test]
    fn prose_long_word_of_repeated_command_names_is_one_path_in_linear_time() {
        let line = "/stop".repeat(20_000);
        let start = std::time::Instant::now();
        let result = prose_marks(&line, &[], |name| name == "stop");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "took too long: {:?}",
            start.elapsed()
        );
        assert!(
            result == vec![(0..line.len(), Mark::new(ProseRole::Path))],
            "{} marks",
            result.len()
        );
    }

    #[test]
    fn prose_quotes_around_a_path_or_number_are_trimmed() {
        for (line, role, text) in [
            ("open 'src/main.rs' now", ProseRole::Path, "src/main.rs"),
            ("'/tmp'", ProseRole::Path, "/tmp"),
            ("'42'", ProseRole::Number, "42"),
        ] {
            let start = line.find(text).unwrap();
            assert_eq!(
                marks(line),
                vec![(start..start + text.len(), Mark::new(role))],
                "line: {line}"
            );
        }
    }

    #[test]
    fn prose_unclosed_quote_before_a_path_is_trimmed() {
        assert_eq!(
            marks("\"src/a.rs"),
            vec![(1..9, Mark::new(ProseRole::Path))]
        );
    }

    #[test]
    fn prose_leading_at_sign_is_not_part_of_the_path() {
        for line in ["@src/main.rs", "@/tmp", "@~/notes"] {
            assert_eq!(
                marks(line),
                vec![(1..line.len(), Mark::new(ProseRole::Path))],
                "line: {line}"
            );
        }
    }

    #[test]
    fn prose_unmatched_opener_does_not_block_other_quotes() {
        for (line, text) in [
            ("the “ character and then \"quoted\"", "\"quoted\""),
            ("an “unclosed one and \"quoted\"", "\"quoted\""),
            ("a “ and “quoted”", "“quoted”"),
            ("“say \"hi\" now”", "“say \"hi\" now”"),
        ] {
            let start = line.find(text).unwrap();
            assert_eq!(
                marks(line),
                vec![(
                    start..start + text.len(),
                    Mark::new(ProseRole::QuotedString)
                )],
                "line: {line}"
            );
        }
    }

    #[test]
    fn prose_long_line_of_mixed_unmatched_openers_runs_in_linear_time() {
        let quoted = "\"quoted\"";
        let line = "“a «b \"c ".repeat(20_000) + quoted;
        let start = std::time::Instant::now();
        let result = marks(&line);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "took too long: {:?}",
            start.elapsed()
        );
        assert_eq!(
            result,
            vec![(
                line.len() - quoted.len()..line.len(),
                Mark::new(ProseRole::QuotedString)
            )]
        );
    }

    #[test]
    fn prose_link_stops_before_trailing_punctuation() {
        let line = "https://a.b/c).";
        assert_eq!(marks(line), vec![(0..13, Mark::new(ProseRole::Link))]);
        assert_eq!(&line[0..13], "https://a.b/c");
    }

    #[test]
    fn prose_unclosed_quote_leaves_only_the_trailing_number() {
        let line = "\"unclosed 3";
        assert_eq!(marks(line), vec![(10..11, Mark::new(ProseRole::Number))]);
    }

    #[test]
    fn prose_strong_then_inline_code_structure_passes_through_unchanged() {
        let structure = vec![
            (0..4, Mark::new(ProseRole::Strong)),
            (
                4..5,
                Mark::new(ProseRole::InlineCode).inside(Some(Mark::new(ProseRole::Strong))),
            ),
        ];
        assert_eq!(prose_marks("see x", &structure, none_command), structure);
    }

    #[test]
    fn prose_mark_inside_combines_precedence_and_modifiers() {
        let inline_in_strong =
            Mark::new(ProseRole::InlineCode).inside(Some(Mark::new(ProseRole::Strong)));
        assert_eq!(
            inline_in_strong,
            Mark {
                role: ProseRole::InlineCode,
                modifier: Modifier::BOLD,
            }
        );

        let emphasis_in_strong =
            Mark::new(ProseRole::Emphasis).inside(Some(Mark::new(ProseRole::Strong)));
        assert_eq!(emphasis_in_strong.role, ProseRole::Emphasis);
        assert_eq!(
            emphasis_in_strong.modifier,
            Modifier::BOLD | Modifier::ITALIC
        );

        let number_in_quote =
            Mark::new(ProseRole::Number).inside(Some(Mark::new(ProseRole::Quote)));
        assert_eq!(number_in_quote.role, ProseRole::Quote);

        let number_in_heading =
            Mark::new(ProseRole::Number).inside(Some(Mark::new(ProseRole::Heading)));
        assert_eq!(number_in_heading.role, ProseRole::Heading);
        assert_eq!(number_in_heading.modifier, Modifier::BOLD);
    }

    #[test]
    fn prose_heading_outranks_a_quoted_word_and_a_number() {
        let line = "# a \"b\" 3";
        let structure = vec![(0..line.len(), Mark::new(ProseRole::Heading))];
        assert_eq!(prose_marks(line, &structure, none_command), structure);
    }

    #[test]
    fn prose_quotes_spanning_inline_code_ignore_its_content() {
        let line = "\"keep\" calm\"";
        let structure = vec![(5..6, Mark::new(ProseRole::InlineCode))];
        let result = prose_marks(line, &structure, none_command);
        assert_eq!(
            result,
            vec![
                (0..5, Mark::new(ProseRole::QuotedString)),
                (5..6, Mark::new(ProseRole::InlineCode)),
                (6..12, Mark::new(ProseRole::QuotedString)),
            ]
        );
    }

    #[test]
    fn prose_non_ascii_text_stays_on_character_boundaries() {
        let line = "café: see répertoire/dossier.txt and «bonjour»";
        let result = marks(line);
        for (range, _) in &result {
            assert!(line.is_char_boundary(range.start));
            assert!(line.is_char_boundary(range.end));
        }
        assert!(result.iter().any(|(_, m)| m.role == ProseRole::Path));
        assert!(
            result
                .iter()
                .any(|(_, m)| m.role == ProseRole::QuotedString)
        );
    }

    #[test]
    fn prose_twenty_thousand_unmatched_quotes_stay_unmatched_and_run_in_linear_time() {
        let line = "\"".repeat(20_000);
        let start = std::time::Instant::now();
        let result = marks(&line);
        assert!(result.is_empty());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "took too long: {:?}",
            start.elapsed()
        );
    }
}
