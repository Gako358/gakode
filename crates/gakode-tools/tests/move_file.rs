mod common;

use gakode_contracts::ToolStatus;
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

#[tokio::test]
async fn move_file_refuses_to_replace_an_existing_destination_confined() {
    let root = TempRoot::new("move-exists-confined");
    std::fs::write(root.join("src.txt"), "src").unwrap();
    std::fs::write(root.join("dst.txt"), "dst").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__move_file",
        json!({"source": root.join("src.txt").to_string_lossy(), "destination": root.join("dst.txt").to_string_lossy()}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Error);
    assert_eq!(
        std::fs::read_to_string(root.join("src.txt")).unwrap(),
        "src"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("dst.txt")).unwrap(),
        "dst"
    );
}

#[tokio::test]
async fn move_file_refuses_to_replace_an_existing_destination_unconfined() {
    let root = TempRoot::new("move-exists-unconfined");
    std::fs::write(root.join("src.txt"), "src").unwrap();
    std::fs::write(root.join("dst.txt"), "dst").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__move_file",
        json!({"source": root.join("src.txt").to_string_lossy(), "destination": root.join("dst.txt").to_string_lossy()}),
        false,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Error);
    assert_eq!(
        std::fs::read_to_string(root.join("src.txt")).unwrap(),
        "src"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("dst.txt")).unwrap(),
        "dst"
    );
}

#[tokio::test]
async fn move_file_relative_paths_resolve_against_root() {
    let root = TempRoot::new("move-relative");
    std::fs::write(root.join("src.txt"), "src").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    for confine in [true, false] {
        std::fs::write(root.join("src.txt"), "src").unwrap();
        let _ = std::fs::remove_file(root.join("dst.txt"));
        let result = call(
            &tools,
            "gakode__move_file",
            json!({"source": "src.txt", "destination": "dst.txt"}),
            confine,
        )
        .await;
        assert_eq!(
            result.status,
            ToolStatus::Ok,
            "confine={confine}: {result:?}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("dst.txt")).unwrap(),
            "src"
        );
    }
}
