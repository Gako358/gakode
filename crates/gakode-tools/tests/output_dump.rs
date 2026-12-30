mod common;

use std::os::unix::fs::{PermissionsExt, symlink};

use gakode_contracts::{ToolContent, ToolStatus};
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

/// The only test touching the shared, hard-coded `/tmp/gakode` dump directory, so it owns that
/// resource for its whole run without racing another test over it.
#[tokio::test]
async fn output_dump_directory_is_private_and_resists_a_planted_symlink() {
    let root = TempRoot::new("output-dump-root");
    let big = "x".repeat(5000);
    std::fs::write(root.join("big.txt"), &big).unwrap();

    let _ = std::fs::remove_dir_all("/tmp/gakode");
    let _ = std::fs::remove_file("/tmp/gakode");

    let decoy = TempRoot::new("output-dump-decoy");
    symlink(&decoy.path, "/tmp/gakode").unwrap();

    let tools = Tools::new(root.path.clone(), false, 100);
    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("big.txt").to_string_lossy()}),
        true,
    )
    .await;
    assert_eq!(result.status, ToolStatus::Ok);
    let ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text content")
    };
    // Refused to follow the planted symlink: falls back to the full, uncut text instead of
    // writing through it, and the decoy directory it points at stays untouched.
    assert_eq!(text, &big);
    assert_eq!(std::fs::read_dir(&decoy.path).unwrap().count(), 0);

    // Clear the decoy and let the real implementation (re)create a private directory.
    std::fs::remove_file("/tmp/gakode").unwrap();
    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("big.txt").to_string_lossy()}),
        true,
    )
    .await;
    assert_eq!(result.status, ToolStatus::Ok);
    let ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text content")
    };
    assert!(text.len() < big.len());
    assert!(text.contains("/tmp/gakode/"));

    let dir_mode = std::fs::metadata("/tmp/gakode")
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    let dump_file = std::fs::read_dir("/tmp/gakode")
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.path().extension().is_some_and(|ext| ext == "txt"))
        .expect("a dump file");
    let file_mode = dump_file.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);

    std::fs::remove_dir_all("/tmp/gakode").unwrap();
}
