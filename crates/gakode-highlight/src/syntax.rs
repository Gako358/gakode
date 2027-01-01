use std::borrow::Cow;
use std::sync::OnceLock;

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Comment,
    Keyword,
    Operator,
    String,
    Constant,
    Function,
    Type,
    Tag,
    Attribute,
    Number,
    Escape,
    Regexp,
    Annotation,
    Inserted,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub start: usize,
    pub end: usize,
    pub class: Class,
}

pub(crate) fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

const ALIASES: &[(&str, &str)] = &[
    ("elisp", "el"),
    ("emacs-lisp", "el"),
    ("mjs", "js"),
    ("cjs", "js"),
    ("jsx", "tsx"),
    ("jsonc", "json"),
    ("shell", "sh"),
    ("golang", "go"),
];

fn dealias(word: &str) -> &str {
    for (from, to) in ALIASES {
        if word.eq_ignore_ascii_case(from) {
            return to;
        }
    }
    word
}

fn first_word(info: &str) -> &str {
    let trimmed = info.trim();
    let end = trimmed
        .find(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .unwrap_or(trimmed.len());
    &trimmed[..end]
}

/// Resolves a fenced code block's info string to a bundled syntax.
pub(crate) fn resolve_fence(info: &str) -> Option<&'static SyntaxReference> {
    let word = first_word(info);
    if word.is_empty() {
        return None;
    }
    if !word.contains('/')
        && let Some(found) = syntax_set().find_syntax_by_token(dealias(word))
    {
        return Some(found);
    }
    resolve_path(word)
}

/// Resolves a file path to a bundled syntax, by basename then by successive suffixes.
pub(crate) fn resolve_path(path: &str) -> Option<&'static SyntaxReference> {
    let basename = path.rsplit('/').next().unwrap_or(path);
    if basename.is_empty() {
        return None;
    }
    if let Some(found) = syntax_set().find_syntax_by_extension(dealias(basename)) {
        return Some(found);
    }
    let mut rest = basename;
    while let Some(idx) = rest.find('.') {
        rest = &rest[idx + 1..];
        if rest.is_empty() {
            break;
        }
        if let Some(found) = syntax_set().find_syntax_by_extension(dealias(rest)) {
            return Some(found);
        }
    }
    None
}

fn needs_at_guard(syntax_name: &str) -> bool {
    matches!(syntax_name, "Scala" | "MediaWiki" | "Typst")
}

fn guard_at_sign(line: &str) -> Cow<'_, str> {
    if !line.contains('@') {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        if c == '@'
            && let Some(&(_, next)) = chars.peek()
            && !(next.is_alphanumeric() || next.is_whitespace() || "_$()[]{}'\";,.`".contains(next))
        {
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    Cow::Owned(out)
}

pub(crate) fn new_state(syntax: &SyntaxReference) -> (ParseState, ScopeStack) {
    (ParseState::new(syntax), ScopeStack::new())
}

/// Parses one line, clipping run byte ranges to `line`'s length. `line` must not contain `\n`.
/// Returns `None` on a parse error; the caller must then leave this line and every
/// later line in the document plain, since `state`/`stack` are no longer reliable.
pub(crate) fn parse_line(
    state: &mut ParseState,
    stack: &mut ScopeStack,
    syntax: &SyntaxReference,
    line: &str,
) -> Option<Vec<Run>> {
    let set = syntax_set();
    let limit = line.len();
    let guarded = if needs_at_guard(&syntax.name) {
        guard_at_sign(line)
    } else {
        Cow::Borrowed(line)
    };
    let mut with_nl = String::with_capacity(guarded.len() + 1);
    with_nl.push_str(&guarded);
    with_nl.push('\n');
    let ops = state.parse_line(&with_nl, set).ok()?;

    let mut runs = Vec::new();
    let mut pos = 0usize;
    for (raw_pos, op) in ops {
        let at = raw_pos.min(limit);
        if at > pos {
            push_run(&mut runs, pos, at, classify(stack.as_slice()));
            pos = at;
        }
        let _ = stack.apply(&op);
    }
    if pos < limit {
        push_run(&mut runs, pos, limit, classify(stack.as_slice()));
    }
    Some(runs)
}

fn push_run(runs: &mut Vec<Run>, start: usize, end: usize, class: Option<Class>) {
    if start >= end {
        return;
    }
    let Some(class) = class else { return };
    if let Some(last) = runs.last_mut()
        && last.end == start
        && last.class == class
    {
        last.end = end;
        return;
    }
    runs.push(Run { start, end, class });
}

enum ClassOutcome {
    Class(Class),
    Stop,
}

fn scope_has_prefix(scope: &str, prefix: &str) -> bool {
    match scope.strip_prefix(prefix) {
        Some(rest) => rest.is_empty() || rest.starts_with('.'),
        None => false,
    }
}

const CLASS_ROWS: &[(&[&str], Class)] = &[
    (&["constant.character.escape"], Class::Escape),
    (&["constant.numeric", "storage.type.numeric"], Class::Number),
    (&["string.regexp", "source.regexp"], Class::Regexp),
    (
        &[
            "variable.annotation",
            "punctuation.definition.annotation",
            "punctuation.decorator",
        ],
        Class::Annotation,
    ),
    (&["comment"], Class::Comment),
    (
        &[
            "constant",
            "support.constant",
            "variable.language",
            "support.function",
            "support.macro",
        ],
        Class::Constant,
    ),
    (&["string", "markup.raw"], Class::String),
    (&["keyword.operator"], Class::Operator),
    (&["keyword", "storage"], Class::Keyword),
    (
        &[
            "entity.name.function",
            "entity.name.macro",
            "entity.name.section",
            "variable.function",
            "markup.heading",
        ],
        Class::Function,
    ),
    (&["entity.name.tag"], Class::Tag),
    (&["entity.other.attribute-name"], Class::Attribute),
    (
        &[
            "entity.name",
            "entity.other.inherited-class",
            "support.type",
            "support.class",
            "variable.type",
        ],
        Class::Type,
    ),
];

const STOP_PREFIXES: &[&str] = &[
    "variable",
    "source",
    "text",
    "meta.interpolation",
    "meta.template.expression",
];

fn classify_one(scope: &str) -> Option<ClassOutcome> {
    for (prefixes, class) in CLASS_ROWS {
        if prefixes.iter().any(|p| scope_has_prefix(scope, p)) {
            return Some(ClassOutcome::Class(*class));
        }
    }
    if scope_has_prefix(scope, "markup.inserted") {
        return Some(ClassOutcome::Class(Class::Inserted));
    }
    if scope_has_prefix(scope, "markup.deleted") {
        return Some(ClassOutcome::Class(Class::Deleted));
    }
    if STOP_PREFIXES.iter().any(|p| scope_has_prefix(scope, p)) {
        return Some(ClassOutcome::Stop);
    }
    None
}

fn classify(stack: &[Scope]) -> Option<Class> {
    let texts: Vec<String> = stack.iter().map(|s| s.build_string()).collect();
    let has_json_key = texts
        .iter()
        .any(|t| scope_has_prefix(t, "meta.mapping.key.json"));
    for text in texts.iter().rev() {
        match classify_one(text) {
            Some(ClassOutcome::Class(Class::String)) if has_json_key => {
                return Some(Class::Attribute);
            }
            Some(ClassOutcome::Class(class)) => return Some(class),
            Some(ClassOutcome::Stop) => break,
            None => continue,
        }
    }
    if texts
        .last()
        .is_some_and(|t| scope_has_prefix(t, "punctuation"))
    {
        return Some(Class::Operator);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_engine_resolves_by_fence_token() {
        assert_eq!(
            resolve_fence("rust,ignore").map(|s| s.name.as_str()),
            Some("Rust")
        );
        assert_eq!(resolve_fence("text").map(|s| s.name.as_str()), None);
    }

    #[test]
    fn highlight_engine_resolves_by_path() {
        assert_eq!(
            resolve_fence("src/main.rs").map(|s| s.name.as_str()),
            Some("Rust")
        );
        assert_eq!(
            resolve_fence("Cargo.lock").map(|s| s.name.as_str()),
            Some("TOML")
        );
        assert!(resolve_fence(".bashrc").is_some());
    }

    #[test]
    fn highlight_engine_resolves_aliases() {
        assert!(resolve_fence("elisp").is_some());
        assert_eq!(
            resolve_fence("mjs").map(|s| s.name.as_str()),
            Some("JavaScript")
        );
        assert_eq!(resolve_fence("golang").map(|s| s.name.as_str()), Some("Go"));
    }

    fn classes_for(lang: &str, line: &str) -> Vec<Class> {
        let syntax = syntax_set()
            .find_syntax_by_token(lang)
            .unwrap_or_else(|| panic!("no bundled syntax for {lang:?}"));
        let (mut state, mut stack) = new_state(syntax);
        let runs = parse_line(&mut state, &mut stack, syntax, line).unwrap_or_default();
        runs.into_iter().map(|r| r.class).collect()
    }

    #[test]
    fn highlight_engine_classifies_escape_sequences() {
        assert!(classes_for("rust", r#"let s = "a\nb";"#).contains(&Class::Escape));
        assert!(classes_for("json", r#"{"a": "x\ny"}"#).contains(&Class::Escape));
    }

    #[test]
    fn highlight_engine_classifies_numbers() {
        assert!(classes_for("js", "let x = 42;").contains(&Class::Number));
        assert!(classes_for("scala", "val x = 42").contains(&Class::Number));
    }

    #[test]
    fn highlight_engine_classifies_regular_expressions() {
        // `two-face`'s bundled Scala and Python grammars do not scope a regex-flavoured
        // string (`"abc".r`, `re.compile(r"abc")`) as `string.regexp`/`source.regexp`; only
        // JavaScript's real regex literal syntax does among the required languages.
        assert!(classes_for("js", "let r = /abc/gi;").contains(&Class::Regexp));
    }

    #[test]
    fn highlight_engine_classifies_annotations() {
        assert!(classes_for("python", "@staticmethod").contains(&Class::Annotation));
        assert!(classes_for("scala", "@deprecated").contains(&Class::Annotation));
    }

    fn class_at(lang: &str, line: &str, needle: &str) -> Option<Class> {
        let syntax = syntax_set()
            .find_syntax_by_token(lang)
            .unwrap_or_else(|| panic!("no bundled syntax for {lang:?}"));
        let (mut state, mut stack) = new_state(syntax);
        let runs = parse_line(&mut state, &mut stack, syntax, line).expect("line parses");
        let at = line.find(needle).expect("needle is in the line");
        runs.iter()
            .find(|r| r.start <= at && at < r.end)
            .map(|r| r.class)
    }

    #[test]
    fn highlight_engine_classifies_punctuation_as_operator() {
        for lang in ["rust", "js"] {
            for needle in ["(", ",", ")", ";"] {
                assert_eq!(
                    class_at(lang, "foo(a, b);", needle),
                    Some(Class::Operator),
                    "{needle:?} in {lang}"
                );
            }
            assert_eq!(class_at(lang, "foo(a, b);", "a"), None, "{lang}");
        }
    }

    #[test]
    fn highlight_engine_punctuation_keeps_an_enclosing_class() {
        for needle in ["\"", "(y", ", z", ");\""] {
            assert_eq!(
                class_at("rust", r#"foo("x(y, z);");"#, needle),
                Some(Class::String),
                "{needle:?}"
            );
        }
        for needle in ["//", "(a", ", b", ");"] {
            assert_eq!(
                class_at("rust", "// foo(a, b);", needle),
                Some(Class::Comment),
                "{needle:?}"
            );
        }
        assert_eq!(
            class_at("python", "@staticmethod", "@"),
            Some(Class::Annotation)
        );
        assert_eq!(
            class_at("json", r#"{"a": "b"}"#, "\"a"),
            Some(Class::Attribute)
        );
    }

    #[test]
    fn highlight_engine_json_keys_classify_as_attribute() {
        assert!(classes_for("json", r#"{"a": "b"}"#).contains(&Class::Attribute));
        assert!(!classes_for("json", r#"{"a": "b"}"#).contains(&Class::Tag));
    }

    #[test]
    fn highlight_engine_scala_guard_avoids_loop() {
        let syntax = syntax_set().find_syntax_by_token("scala").unwrap();
        let (mut state, mut stack) = new_state(syntax);
        for input in [
            "class A @+",
            "trait T @+",
            "type T = A @+",
            "class name @> x",
        ] {
            let runs = parse_line(&mut state, &mut stack, syntax, input).unwrap_or_default();
            assert!(runs.iter().all(|r| r.end <= input.len()));
        }
    }
}
