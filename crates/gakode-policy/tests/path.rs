use std::path::Path;

use gakode_policy::inside;
use serde_json::json;

#[test]
fn escaping_the_root_is_not_inside() {
    let root = Path::new("/home/user/project");
    let args = json!({ "path": "../x" });
    assert!(!inside(root, &args));
}

#[test]
fn a_git_path_is_not_inside() {
    let root = Path::new("/home/user/project");
    let args = json!({ "path": ".git/config" });
    assert!(!inside(root, &args));
}

#[test]
fn a_plain_project_path_is_inside() {
    let root = Path::new("/home/user/project");
    let args = json!({ "path": "src/main.rs" });
    assert!(inside(root, &args));
}

#[test]
fn source_and_destination_must_both_be_inside() {
    let root = Path::new("/home/user/project");
    let args = json!({ "source": "src/a.rs", "destination": "../b.rs" });
    assert!(!inside(root, &args));
}

#[test]
fn a_call_with_no_path_arguments_is_trivially_confined() {
    let root = Path::new("/home/user/project");
    let args = json!({ "name": "review-standards" });
    assert!(inside(root, &args));
}
