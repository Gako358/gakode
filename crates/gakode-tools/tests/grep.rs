mod common;

use gakode_contracts::{ToolContent, ToolStatus};
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

fn fixture() -> TempRoot {
    let root = TempRoot::new("grep-fixture");
    std::fs::write(root.join("a.txt"), "hello world\n").unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/b.txt"), "hello again\n").unwrap();
    std::fs::write(root.join("sub/c.rs"), "no match here\n").unwrap();
    root
}

fn text_of(result: &gakode_contracts::ToolResult) -> &str {
    let ToolContent::Text { text } = &result.content[0] else {
        panic!("expected text content")
    };
    text
}

#[tokio::test]
async fn grep_files_with_matches() {
    let root = fixture();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__grep",
        json!({"path": root.path.to_string_lossy(), "pattern": "hello"}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok);
    let text = text_of(&result);
    assert!(text.contains("a.txt"));
    assert!(text.contains("b.txt"));
    assert!(!text.contains("c.rs"));
}

#[tokio::test]
async fn grep_content_mode() {
    let root = fixture();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__grep",
        json!({"path": root.path.to_string_lossy(), "pattern": "hello", "output_mode": "content"}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok);
    let text = text_of(&result);
    assert!(text.contains("hello world"));
    assert!(text.contains(":1:"));
}

#[tokio::test]
async fn grep_count_mode() {
    let root = fixture();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__grep",
        json!({"path": root.path.to_string_lossy(), "pattern": "hello", "output_mode": "count"}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok);
    let text = text_of(&result);
    assert!(text.contains("a.txt:1"));
    assert!(text.contains("b.txt:1"));
}

#[tokio::test]
async fn grep_on_a_single_file() {
    let root = fixture();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    for confine in [true, false] {
        let result = call(
            &tools,
            "gakode__grep",
            json!({"path": root.join("a.txt").to_string_lossy(), "pattern": "hello", "output_mode": "content"}),
            confine,
        )
        .await;

        assert_eq!(
            result.status,
            ToolStatus::Ok,
            "confine={confine}: {result:?}"
        );
        let text = text_of(&result);
        assert!(text.contains("hello world"), "confine={confine}: {text:?}");
    }
}
