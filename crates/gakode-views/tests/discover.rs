use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, OpenMode, ServiceError,
};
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

fn close_then_notice(actions: &[Action]) -> (NoticeLevel, String) {
    let close_count = actions
        .iter()
        .filter(|a| matches!(a, Action::CloseWindow))
        .count();
    assert_eq!(close_count, 1, "expected exactly one CloseWindow action");
    let notice_count = actions
        .iter()
        .filter(|a| matches!(a, Action::Notice { .. }))
        .count();
    assert_eq!(notice_count, 1, "expected exactly one Notice action");

    let close_index = actions
        .iter()
        .position(|a| matches!(a, Action::CloseWindow))
        .unwrap();
    let notice_index = actions
        .iter()
        .position(|a| matches!(a, Action::Notice { .. }))
        .unwrap();
    assert!(
        close_index < notice_index,
        "expected CloseWindow before Notice"
    );

    match &actions[notice_index] {
        Action::Notice { level, text } => (*level, text.clone()),
        _ => unreachable!(),
    }
}

#[test]
fn closes_and_notices_when_no_roots_are_configured() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        60,
        20,
    );
    let tag = h.requests()[0].0;
    h.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Invalid {
                message: "no project roots set (projects.discover)".into(),
            },
        },
    );
    let actions = h.actions();
    let (level, text) = close_then_notice(&actions);
    assert!(matches!(level, NoticeLevel::Warn));
    assert_eq!(
        text,
        "no project roots set (projects.discover); SPC p r adds a project"
    );
}

#[test]
fn closes_and_notices_when_nothing_new_is_found() {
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
    let actions = h.actions();
    let (level, text) = close_then_notice(&actions);
    assert!(matches!(level, NoticeLevel::Info));
    assert_eq!(text, "no new projects found; SPC p r adds a project");
}

#[test]
fn closes_and_notices_on_other_discovery_errors() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        60,
        20,
    );
    let tag = h.requests()[0].0;
    h.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Failed {
                message: "cannot read /tmp/missing: No such file or directory".into(),
            },
        },
    );
    let actions = h.actions();
    let (level, text) = close_then_notice(&actions);
    assert!(matches!(level, NoticeLevel::Error));
    assert_eq!(text, "cannot read /tmp/missing: No such file or directory");
}

#[test]
fn selection_stays_visible_in_a_list_longer_than_the_popup() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        40,
        4,
    );
    let tag = h.requests()[0].0;
    let paths: Vec<std::path::PathBuf> = (0..10)
        .map(|i| std::path::PathBuf::from(format!("/home/me/proj-{i}")))
        .collect();
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Paths { paths },
        },
    );
    for _ in 0..9 {
        h.key("j");
    }
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("/home/me/proj-9"),
        "selected entry must stay visible, got: {screen}"
    );
}

#[test]
fn render_strips_control_characters_but_enter_opens_the_exact_path() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        60,
        20,
    );
    let tag = h.requests()[0].0;
    let dirty = "/home/me/evil\u{1b}[31mname\nwith\ttab";
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Paths {
                paths: vec![dirty.into()],
            },
        },
    );

    let screen = h.screen();
    for row in &screen {
        assert!(!row.contains('\u{1b}'), "row has an ESC byte: {row:?}");
        assert!(!row.contains('\n'), "row has an embedded newline: {row:?}");
        assert!(!row.contains('\t'), "row has an embedded tab: {row:?}");
    }
    let joined = screen.join("\n");
    assert!(joined.contains("/home/me/evil[31mname with tab"));

    h.key("RET");
    let actions = h.actions();
    let opened = actions.iter().find_map(|a| match a {
        Action::Request {
            req: ClientRequest::ProjectOpen { root, .. },
            ..
        } => Some(root.clone()),
        _ => None,
    });
    assert_eq!(opened, Some(std::path::PathBuf::from(dirty)));
}

#[test]
fn error_notice_strips_control_characters() {
    let mut h = Harness::new(
        gakode_views::discover::create(&serde_json::Value::Null),
        60,
        20,
    );
    let tag = h.requests()[0].0;
    h.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Failed {
                message: "cannot read /tmp/\u{1b}evil: No such file or directory".into(),
            },
        },
    );
    let actions = h.actions();
    let (level, text) = close_then_notice(&actions);
    assert!(matches!(level, NoticeLevel::Error));
    assert!(!text.contains('\u{1b}'));
    assert_eq!(text, "cannot read /tmp/evil: No such file or directory");
}
