mod common;

use gakode_contracts::ToolStatus;
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

#[tokio::test]
async fn write_file_creates_missing_parent_directories_confined() {
    let root = TempRoot::new("write-mkdirs-confined");
    let tools = Tools::new(root.path.clone(), false, 50_000);
    let nested = root.join("a/b/c.txt");

    let result = call(
        &tools,
        "gakode__write_file",
        json!({"path": nested.to_string_lossy(), "content": "hi"}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok, "{result:?}");
    assert_eq!(std::fs::read_to_string(&nested).unwrap(), "hi");
}

#[tokio::test]
async fn write_file_creates_missing_parent_directories_unconfined() {
    let root = TempRoot::new("write-mkdirs-unconfined");
    let tools = Tools::new(root.path.clone(), false, 50_000);
    let nested = root.join("a/b/c.txt");

    let result = call(
        &tools,
        "gakode__write_file",
        json!({"path": nested.to_string_lossy(), "content": "hi"}),
        false,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok, "{result:?}");
    assert_eq!(std::fs::read_to_string(&nested).unwrap(), "hi");
}
