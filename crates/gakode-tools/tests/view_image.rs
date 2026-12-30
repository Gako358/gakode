mod common;

use gakode_contracts::{ToolContent, ToolStatus};
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

#[tokio::test]
async fn view_image_rejects_a_file_that_is_not_an_image() {
    let root = TempRoot::new("view-image-fake");
    // Named like an image, but its content is plain text: the extension must not be trusted.
    std::fs::write(root.join("fake.png"), "not actually a png").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    for confine in [true, false] {
        let result = call(
            &tools,
            "gakode__view_image",
            json!({"path": root.join("fake.png").to_string_lossy()}),
            confine,
        )
        .await;
        assert_eq!(
            result.status,
            ToolStatus::Error,
            "confine={confine}: {result:?}"
        );
    }
}

#[tokio::test]
async fn view_image_accepts_a_real_png() {
    let root = TempRoot::new("view-image-real");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[0u8; 32]);
    std::fs::write(root.join("real.png"), &png).unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__view_image",
        json!({"path": root.join("real.png").to_string_lossy()}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok, "{result:?}");
    let ToolContent::Image { media_type, .. } = &result.content[0] else {
        panic!("expected image content")
    };
    assert_eq!(media_type, "image/png");
}
