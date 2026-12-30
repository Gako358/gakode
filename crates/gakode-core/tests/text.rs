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
