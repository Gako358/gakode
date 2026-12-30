use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, OpenMode};
use gakode_tui::{Action, Harness};

#[test]
fn sends_project_discover_lists_paths_and_opens_the_selected_one() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        60,
        20,
    );

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    assert!(matches!(requests[0].1, ClientRequest::ProjectDiscover));
    let tag = requests[0].0;

    let screen = h.screen().join("\n");
    assert!(screen.contains("looking for new projects"));

    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Paths {
                paths: vec!["/home/me/proj-a".into(), "/home/me/proj-b".into()],
            },
        },
    );
    let screen = h.screen().join("\n");
    assert!(screen.contains("/home/me/proj-a"));
    assert!(screen.contains("/home/me/proj-b"));

    h.key("j");
    h.key("RET");
    let actions = h.actions();
    assert!(actions.iter().any(|a| matches!(a, Action::CloseWindow)));
    let opened = actions.iter().find_map(|a| match a {
        Action::Request {
            req: ClientRequest::ProjectOpen { root, mode },
            ..
        } => Some((root, mode)),
        _ => None,
    });
    let (root, mode) = opened.expect("expected a ProjectOpen action");
    assert_eq!(root, &std::path::PathBuf::from("/home/me/proj-b"));
    assert!(matches!(mode, OpenMode::Default));
}

#[test]
fn no_new_projects_is_shown_plainly() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        60,
        20,
    );
    let tag = h.requests()[0].0;
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Paths { paths: vec![] },
        },
    );
    let screen = h.screen().join("\n");
    assert!(screen.contains("no new projects found"));
}
