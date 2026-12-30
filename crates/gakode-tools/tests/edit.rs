mod common;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Arc;

use gakode_contracts::ToolStatus;
use gakode_tools::Tools;
use serde_json::json;

use common::{TempRoot, call};

#[tokio::test]
async fn edit_file_without_a_match_is_an_error() {
    let root = TempRoot::new("edit-no-match");
    std::fs::write(root.join("a.txt"), "foo bar foo").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__edit_file",
        json!({"path": root.join("a.txt").to_string_lossy(), "original_content": "zzz", "new_content": "q"}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Error);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "foo bar foo"
    );
}

#[tokio::test]
async fn edit_file_with_two_matches_needs_all_occurrences() {
    let root = TempRoot::new("edit-two-matches");
    std::fs::write(root.join("a.txt"), "foo bar foo").unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let without_flag = call(
        &tools,
        "gakode__edit_file",
        json!({"path": root.join("a.txt").to_string_lossy(), "original_content": "foo", "new_content": "baz"}),
        true,
    )
    .await;
    assert_eq!(without_flag.status, ToolStatus::Error);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "foo bar foo"
    );

    let with_flag = call(
        &tools,
        "gakode__edit_file",
        json!({
            "path": root.join("a.txt").to_string_lossy(),
            "original_content": "foo",
            "new_content": "baz",
            "all_occurrences": true,
        }),
        true,
    )
    .await;
    assert_eq!(with_flag.status, ToolStatus::Ok);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "baz bar baz"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_parallel_edits_of_one_file_both_land() {
    let root = TempRoot::new("edit-parallel");
    std::fs::write(root.join("a.txt"), "A B C").unwrap();
    let tools = Arc::new(Tools::new(root.path.clone(), false, 50_000));
    let path = root.join("a.txt").to_string_lossy().into_owned();

    let (t1, p1) = (tools.clone(), path.clone());
    let h1 = tokio::spawn(async move {
        call(
            &t1,
            "gakode__edit_file",
            json!({"path": p1, "original_content": "A", "new_content": "X"}),
            true,
        )
        .await
    });
    let (t2, p2) = (tools.clone(), path.clone());
    let h2 = tokio::spawn(async move {
        call(
            &t2,
            "gakode__edit_file",
            json!({"path": p2, "original_content": "C", "new_content": "Y"}),
            true,
        )
        .await
    });

    let r1 = h1.await.unwrap();
    let r2 = h2.await.unwrap();

    assert_eq!(r1.status, ToolStatus::Ok);
    assert_eq!(r2.status, ToolStatus::Ok);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "X B Y"
    );
}

/// A relative spelling, an absolute one, and one through a symlink, all name the same file and
/// must share one lock, or one edit's read-modify-write can clobber the other's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_file_under_different_spellings_shares_one_lock() {
    let root = TempRoot::new("edit-same-file-spellings");
    std::fs::write(root.join("a.txt"), "A B C").unwrap();
    symlink(root.join("a.txt"), root.join("link.txt")).unwrap();
    let tools = Arc::new(Tools::new(root.path.clone(), false, 50_000));
    let absolute = root.join("a.txt").to_string_lossy().into_owned();
    let via_symlink = root.join("link.txt").to_string_lossy().into_owned();

    let t1 = tools.clone();
    let h1 = tokio::spawn(async move {
        call(
            &t1,
            "gakode__edit_file",
            json!({"path": absolute, "original_content": "A", "new_content": "X"}),
            true,
        )
        .await
    });
    let t2 = tools.clone();
    let h2 = tokio::spawn(async move {
        call(
            &t2,
            "gakode__edit_file",
            json!({"path": via_symlink, "original_content": "C", "new_content": "Y"}),
            true,
        )
        .await
    });

    let r1 = h1.await.unwrap();
    let r2 = h2.await.unwrap();

    assert_eq!(r1.status, ToolStatus::Ok);
    assert_eq!(r2.status, ToolStatus::Ok);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "X B Y"
    );
}

#[tokio::test]
async fn edit_keeps_the_file_mode() {
    let root = TempRoot::new("edit-mode");
    let path = root.join("a.txt");
    std::fs::write(&path, "hello").unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o640);
    std::fs::set_permissions(&path, perms).unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result =
        call(&tools, "gakode__edit_file", json!({"path": path.to_string_lossy(), "original_content": "hello", "new_content": "world"}), true)
            .await;

    assert_eq!(result.status, ToolStatus::Ok);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
}

/// Proven by inode identity: an fd opened on the file before the edit still sees the full,
/// untouched original content afterwards, because the edit replaced the directory entry with a
/// rename rather than truncating the original file in place.
#[tokio::test]
async fn edit_never_leaves_a_half_written_file() {
    use std::io::Read;
    let root = TempRoot::new("edit-atomic");
    let path = root.join("a.txt");
    std::fs::write(&path, "original content").unwrap();
    let mut old_fd = std::fs::File::open(&path).unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__edit_file",
        json!({"path": path.to_string_lossy(), "original_content": "original", "new_content": "replaced"}),
        true,
    )
    .await;
    assert_eq!(result.status, ToolStatus::Ok);

    let mut via_old_fd = String::new();
    old_fd.read_to_string(&mut via_old_fd).unwrap();
    assert_eq!(via_old_fd, "original content");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced content");
}

#[tokio::test]
async fn edit_writes_through_a_final_symlink_with_confine() {
    let root = TempRoot::new("edit-symlink-leaf");
    std::fs::write(root.join("real.txt"), "hello").unwrap();
    symlink(root.join("real.txt"), root.join("link.txt")).unwrap();
    let tools = Tools::new(root.path.clone(), false, 50_000);

    let result = call(
        &tools,
        "gakode__edit_file",
        json!({"path": root.join("link.txt").to_string_lossy(), "original_content": "hello", "new_content": "world"}),
        true,
    )
    .await;

    assert_eq!(result.status, ToolStatus::Ok, "{result:?}");
    assert!(
        std::fs::symlink_metadata(root.join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(root.join("real.txt")).unwrap(),
        "world"
    );
}
