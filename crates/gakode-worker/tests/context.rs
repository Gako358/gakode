//! `AGENTS.md` is read from the project root only (IF-06, D-16): not through a
//! symlink that resolves outside the root, and cut above a size limit.
mod support;

use gakode_worker::context::{MAX_AGENTS_MD_BYTES, read_context};
use support::TempDir;

#[test]
fn agents_md_is_read_from_the_root() {
    let dir = TempDir::new("agents-plain");
    std::fs::write(dir.path().join("AGENTS.md"), "hello agent").unwrap();
    let files = read_context(dir.path());
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "AGENTS.md");
    assert_eq!(files[0].text, "hello agent");
}

#[test]
fn missing_agents_md_is_empty() {
    let dir = TempDir::new("agents-missing");
    assert!(read_context(dir.path()).is_empty());
}

#[test]
fn a_symlink_within_the_root_is_followed() {
    let dir = TempDir::new("agents-inner-symlink");
    std::fs::write(dir.path().join("real.md"), "inner content").unwrap();
    std::os::unix::fs::symlink(dir.path().join("real.md"), dir.path().join("AGENTS.md")).unwrap();
    let files = read_context(dir.path());
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].text, "inner content");
}

#[test]
fn a_symlink_that_leaves_the_root_is_refused() {
    let root = TempDir::new("agents-escape-root");
    let outside = TempDir::new("agents-escape-outside");
    std::fs::write(outside.path().join("secret.md"), "do not leak this").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.md"),
        root.path().join("AGENTS.md"),
    )
    .unwrap();

    let files = read_context(root.path());
    assert!(
        files.is_empty(),
        "a symlink leaving the root must not be followed: {files:?}"
    );
}

#[test]
fn an_oversized_agents_md_is_cut_not_refused() {
    let dir = TempDir::new("agents-oversized");
    let big = "a".repeat(MAX_AGENTS_MD_BYTES + 10_000);
    std::fs::write(dir.path().join("AGENTS.md"), &big).unwrap();

    let files = read_context(dir.path());
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].text.len(), MAX_AGENTS_MD_BYTES);
}
