use std::path::Path;

use gakode_core::{AttentionId, CallId, ChatId, ProjectId, TermId, TurnId};

#[test]
fn project_id_from_root_is_deterministic_and_prefixed() {
    let a = ProjectId::from_root(Path::new("/tmp"));
    let b = ProjectId::from_root(Path::new("/tmp"));
    assert_eq!(a, b);
    assert!(a.as_str().starts_with("p-"));
    assert_eq!(a.as_str().len(), "p-".len() + 16);
}

#[test]
fn project_id_differs_for_different_roots() {
    let a = ProjectId::from_root(Path::new("/tmp"));
    let b = ProjectId::from_root(Path::new("/"));
    assert_ne!(a, b);
}

#[test]
fn generated_ids_have_the_right_prefix_and_are_unique() {
    assert!(ChatId::new().as_str().starts_with("c-"));
    assert!(TurnId::new().as_str().starts_with("u-"));
    assert!(CallId::new().as_str().starts_with("t-"));
    assert!(TermId::new().as_str().starts_with("m-"));
    assert!(AttentionId::new().as_str().starts_with("a-"));
    assert_ne!(ChatId::new(), ChatId::new());
}

#[test]
fn ids_with_new_also_implement_default() {
    let id: ChatId = ChatId::default();
    assert!(id.as_str().starts_with("c-"));
}

#[test]
fn ids_round_trip_through_json_and_display() {
    let id = ChatId::new();
    let json = serde_json::to_string(&id).unwrap();
    let back: ChatId = serde_json::from_str(&json).unwrap();
    assert_eq!(id, back);
    assert_eq!(format!("{id}"), id.as_str());
}

#[test]
fn ids_convert_from_str_and_string() {
    let from_str: ChatId = "c-custom".into();
    let from_string: ChatId = String::from("c-custom").into();
    assert_eq!(from_str, from_string);
    assert_eq!(from_str.as_str(), "c-custom");
}
