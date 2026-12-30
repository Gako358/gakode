mod common;

use std::os::unix::fs::symlink;

use gakode_contracts::ToolStatus;
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

#[tokio::test]
async fn symlink_out_of_the_root_refused_with_confine() {
    let root = TempRoot::new("symlink-root");
    // /tmp itself is one of the allowed places (IF-10), so "outside" must be somewhere that
    // isn't: not the root, not /tmp, not /nix/store.
    let outside = TempRoot::new_outside_confine("symlink-outside");
    std::fs::write(outside.join("secret.txt"), "classified").unwrap();
    symlink(outside.join("secret.txt"), root.join("link")).unwrap();

    let tools = Tools::new(root.path.clone(), false, 50_000);
    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("link").to_string_lossy()}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Error);
}

#[tokio::test]
async fn parent_swapped_for_a_symlink() {
    let root = TempRoot::new("parent-root");
    let outside = TempRoot::new_outside_confine("parent-outside");
    std::fs::write(outside.join("file.txt"), "classified").unwrap();
    // The directory an ordinary path would resolve through is a symlink, standing in for a
    // parent that was swapped for one between an earlier check and this call.
    symlink(&outside.path, root.join("mid")).unwrap();

    let tools = Tools::new(root.path.clone(), false, 50_000);
    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("mid").join("file.txt").to_string_lossy()}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Error);
}

#[tokio::test]
async fn symlinked_path_allowed_when_not_confined() {
    let root = TempRoot::new("unconfined-root");
    let outside = TempRoot::new("unconfined-outside");
    std::fs::write(outside.join("secret.txt"), "classified").unwrap();
    symlink(outside.join("secret.txt"), root.join("link")).unwrap();

    let tools = Tools::new(root.path.clone(), false, 50_000);
    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": root.join("link").to_string_lossy()}),
        false,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok);
}

#[tokio::test]
async fn relative_path_resolves_against_root_not_process_cwd() {
    let root = TempRoot::new("relative-root");
    std::fs::write(root.join("a.txt"), "hello").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    for confine in [true, false] {
        let result = call(
            &tools,
            "gakode__read_file",
            json!({"path": "a.txt"}),
            confine,
        )
        .await;
        assert_eq!(
            result.status,
            ToolStatus::Ok,
            "confine={confine}: {result:?}"
        );
    }
}

/// IF-10: "with confine = true the allowed places are the root, the Git directories, /tmp or
/// /nix/store"; that rule has no condition on `jailed`.
#[tokio::test]
async fn tmp_is_confine_allowed_even_when_not_jailed() {
    let root = TempRoot::new("unrelated-root");
    let direct = std::env::temp_dir().join(format!(
        "gakode-tools-direct-{}.txt",
        gakode_core::CallId::new().as_str()
    ));
    std::fs::write(&direct, "hello").unwrap();

    let tools = Tools::new(root.path.clone(), false, 50_000);
    let result = call(
        &tools,
        "gakode__read_file",
        json!({"path": direct.to_string_lossy()}),
        true,
    )
    .await;
    let _ = std::fs::remove_file(&direct);

    assert_eq!(result.status, ToolStatus::Ok, "{result:?}");
}
