use std::borrow::Cow;

use gakode_core::{Secret, sanitize, sha256_hex};

#[test]
fn secret_debug_is_redacted() {
    let secret = Secret::new("sk-top-secret".to_string());
    assert_eq!(format!("{secret:?}"), "***");
    assert_eq!(secret.expose(), "sk-top-secret");
}

#[test]
fn sanitize_strips_escape_sequences() {
    let cleaned = sanitize("a\x1b[31mb");
    assert!(!cleaned.contains('\x1b'));
    assert_eq!(cleaned, "a[31mb");
}

#[test]
fn sanitize_keeps_newlines_and_tabs() {
    let text = "line one\n\tline two";
    assert_eq!(sanitize(text), text);
}

#[test]
fn sanitize_is_borrowed_when_nothing_changes() {
    let text = "plain text";
    match sanitize(text) {
        Cow::Borrowed(s) => assert_eq!(s, text),
        Cow::Owned(_) => panic!("expected a borrowed value"),
    }
}

#[test]
fn sanitize_borrows_when_non_ascii_text_has_no_control_chars() {
    let text = "héllo wörld";
    match sanitize(text) {
        Cow::Borrowed(s) => assert_eq!(s, text),
        Cow::Owned(_) => panic!("expected a borrowed value"),
    }
}

/// Copy of `sanitize` as it was before the `clean_text_len` fast path, kept only
/// to prove the optimised version removes exactly the same characters.
fn old_is_control(c: char) -> bool {
    let code = c as u32;
    (code <= 0x1f && c != '\n' && c != '\t') || code == 0x7f || (0x80..=0x9f).contains(&code)
}

fn old_sanitize(s: &str) -> Cow<'_, str> {
    if !s.chars().any(old_is_control) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.chars().filter(|c| !old_is_control(*c)).collect())
}

#[test]
fn sanitize_matches_old_implementation_for_c1_controls() {
    for code in 0x80u32..=0x9f {
        let c = char::from_u32(code).unwrap();
        let s = format!("a{c}b{c}c");
        assert_eq!(sanitize(&s), old_sanitize(&s));
    }
}

#[test]
fn sanitize_matches_old_implementation_across_samples() {
    let samples = [
        "plain ascii text",
        "line one\n\tline two",
        "a\x1b[31mb",
        "\u{80}\u{9f}mixed\u{1}text",
        "héllo wörld\u{85}",
        "",
        "\u{7f}\u{1f}",
        "ends with escape\x1b",
    ];
    for s in samples {
        assert_eq!(sanitize(s), old_sanitize(s));
    }
}

#[test]
fn sha256_hex_matches_known_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}
