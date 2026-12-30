mod common;

use gakode_contracts::{ToolContent, ToolStatus};
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

#[tokio::test]
async fn binary_file_is_an_error() {
    let root = TempRoot::new("binary");
    std::fs::write(root.join("a.bin"), [0u8, 159, 146, 150, 255]).unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("a.bin").to_string_lossy()}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Error);
}

#[tokio::test]
async fn very_long_lines_are_read_whole() {
    let root = TempRoot::new("long-line");
    let line = "a".repeat(200_000);
    std::fs::write(root.join("a.txt"), &line).unwrap();
    let tools = Tools::new(root.path.clone(), false, 500_000);

    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("a.txt").to_string_lossy()}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok);
    let ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text content")
    };
    assert_eq!(text, &line);
}
