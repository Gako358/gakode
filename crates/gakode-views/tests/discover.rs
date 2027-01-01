use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, OpenMode, ServiceError,
};
use gakode_tui::{Action, Harness, PickItem, Place, Then};

fn close_then_pick(actions: Vec<Action>) -> Vec<PickItem> {
    let mut actions = actions.into_iter();
    assert!(matches!(actions.next(), Some(Action::CloseWindow)));
    let Some(Action::Pick { items, .. }) = actions.next() else {
        panic!("expected a Pick action after CloseWindow");
    };
    assert!(actions.next().is_none());
    items
}

#[test]
fn sends_project_discover_and_offers_the_paths_in_a_picker() {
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
    let items = close_then_pick(h.actions());
    let shown: Vec<_> = items
        .iter()
        .map(|i| (i.label.as_str(), i.detail.as_str()))
        .collect();
    assert_eq!(
        shown,
        [("proj-a", "/home/me/proj-a"), ("proj-b", "/home/me/proj-b")]
    );
    let [
        Action::Request {
            req: ClientRequest::ProjectOpen { root, mode },
            then: Then::Open {
                place: Place::Current,
            },
        },
    ] = items[1].actions.as_slice()
    else {
        panic!("expected one ProjectOpen request");
    };
    assert_eq!(root, &std::path::PathBuf::from("/home/me/proj-b"));
    assert!(matches!(mode, OpenMode::Default));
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
fn picker_items_strip_control_characters_but_open_the_exact_path() {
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

    let items = close_then_pick(h.actions());
    assert_eq!(items[0].label, "evil[31mname with tab");
    assert_eq!(items[0].detail, "/home/me/evil[31mname with tab");
    let opened = items[0].actions.iter().find_map(|a| match a {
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
