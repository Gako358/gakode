use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, McpStatus, Overview, ProjectState, ProjectSummary,
    ServiceError,
};
use gakode_core::ProjectId;
use gakode_tui::{Action, Harness, Place};

fn project(id: &ProjectId, name: &str, state: ProjectState) -> ProjectSummary {
    ProjectSummary {
        id: id.clone(),
        root: "/tmp/proj".into(),
        name: name.into(),
        state,
        jailed: true,
        profile: "github".into(),
        mcp: vec![
            McpStatus {
                name: "nix-mcp".into(),
                ok: true,
                message: None,
            },
            McpStatus {
                name: "gh-mcp".into(),
                ok: false,
                message: Some("connection refused".into()),
            },
        ],
        warnings: vec!["dev shell was slow".into()],
        last_used: 0,
    }
}

fn overview_with(projects: Vec<ProjectSummary>) -> Overview {
    Overview {
        projects,
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    }
}

fn respond_status(h: &mut Harness, tag: u64) {
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Status {
                build: "0.1.0".into(),
                running_turns: 2,
                terminals: 3,
                clients: 1,
            },
        },
    );
}

#[test]
fn legacy_arg_shows_project_state_jail_mcp_servers_warnings_and_the_daemon_status_answer() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    assert!(matches!(requests[0].1, ClientRequest::Status));
    let tag = requests[0].0;

    h.overview(overview_with(vec![project(
        &id,
        "proj",
        ProjectState::Ready,
    )]));
    let screen = h.screen().join("\n");
    assert!(screen.contains("ready"));
    assert!(screen.contains("jailed"));
    assert!(screen.contains("nix-mcp"));
    assert!(screen.contains("gh-mcp"));
    assert!(screen.contains("FAILED"));
    assert!(screen.contains("connection refused"));
    assert!(screen.contains("dev shell was slow"));

    respond_status(&mut h, tag);
    let screen = h.screen().join("\n");
    assert!(screen.contains("0.1.0"));
    assert!(screen.contains("2 turns"));
    assert!(screen.contains("3 terminals"));
    assert!(screen.contains("1 clients"));
    assert!(screen.contains("q or Esc to close"));

    for key in ["q", "ESC"] {
        h.key(key);
        assert!(
            matches!(h.actions().as_slice(), [Action::CloseWindow]),
            "{key} closes the status window"
        );
    }
}

#[test]
fn legacy_arg_has_no_dashboard_decision_keys() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![project(
        &id,
        "proj",
        ProjectState::Ready,
    )]));
    for key in ["p", "i", "RET", "j", "k"] {
        h.key(key);
        assert!(
            h.actions().is_empty(),
            "legacy status takes no action on {key}"
        );
    }
}

#[test]
fn new_arg_requests_status_exactly_once_and_opens_no_project() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "scope": "all", "origin": id.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    let requests = h.requests();
    assert_eq!(requests.len(), 1, "exactly one request on open");
    assert!(matches!(requests[0].1, ClientRequest::Status));
    assert!(
        !requests
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::ProjectOpen { .. })),
        "no ProjectOpen is requested"
    );
}

#[test]
fn cold_start_shows_all_projects_once_each_unfiltered() {
    let a = ProjectId::from("p-a");
    let b = ProjectId::from("p-b");
    let c = ProjectId::from("p-c");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![
        project(&a, "alpha", ProjectState::Ready),
        project(&b, "bravo", ProjectState::Closed),
        project(
            &c,
            "charlie",
            ProjectState::Failed {
                failure: gakode_contracts::StartFailure {
                    kind: gakode_contracts::StartFailureKind::WorkerCrashed,
                    message: "boom".into(),
                    can_open_unjailed: true,
                },
            },
        ),
    ]));
    let screen = h.screen().join("\n");
    for name in ["alpha", "bravo", "charlie"] {
        assert_eq!(
            screen.matches(name).count(),
            1,
            "{name} should appear exactly once, got: {screen}"
        );
    }
    assert!(
        !screen.contains("connection refused"),
        "cold start is the list, not a single project's diagnostics"
    );
}

#[test]
fn p_filters_to_origin_then_restores_all() {
    let a = ProjectId::from("p-a");
    let b = ProjectId::from("p-b");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![
        project(&a, "alpha", ProjectState::Ready),
        project(&b, "bravo", ProjectState::Ready),
    ]));

    h.key("p");
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("alpha"),
        "filtered view keeps the origin project"
    );
    assert!(
        !screen.contains("bravo"),
        "filtered view drops the other project"
    );

    h.key("p");
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("alpha") && screen.contains("bravo"),
        "second p restores All"
    );
}

#[test]
fn i_shows_diagnostics_for_the_origin_then_back_to_the_list() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));

    h.key("i");
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("connection refused"),
        "diagnostics for the origin project are shown"
    );

    h.key("i");
    let screen = h.screen().join("\n");
    assert!(
        !screen.contains("connection refused"),
        "i again returns to the list"
    );
}

#[test]
fn j_k_scroll_in_details_mode_without_delegating_to_the_list() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    h.key("i");
    h.key("j");
    h.key("j");
    h.key("k");
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("connection refused"),
        "still in details mode after scrolling"
    );
}

#[test]
fn q_and_esc_close_the_float_from_the_list_and_from_details() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });

    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    h.key("q");
    assert!(matches!(h.actions().as_slice(), [Action::CloseWindow]));

    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    h.key("i");
    h.actions();
    h.key("ESC");
    assert!(matches!(h.actions().as_slice(), [Action::CloseWindow]));
}

#[test]
fn ret_closes_the_window_then_opens_the_target_in_a_split() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));

    h.key("RET");
    let actions = h.actions();
    assert_eq!(actions.len(), 2, "exactly CloseWindow then Open");
    assert!(matches!(actions[0], Action::CloseWindow));
    match &actions[1] {
        Action::Open { spec, place } => {
            assert_eq!(spec.kind, "project");
            assert_eq!(spec.arg, serde_json::json!({ "project": a.as_str() }));
            assert_eq!(*place, Place::Split);
        }
        _ => panic!("expected Action::Open"),
    }
}

#[test]
fn ret_on_a_stale_selection_shows_a_notice_instead_of_acting() {
    let arg = serde_json::json!({ "scope": "all", "origin": serde_json::Value::Null });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![]));

    h.key("RET");
    let actions = h.actions();
    assert_eq!(actions.len(), 1);
    assert!(
        matches!(&actions[0], Action::Notice { .. }),
        "an empty/stale selection notices instead of opening or closing"
    );
}

#[test]
fn a_status_error_only_affects_the_daemon_line() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    let tag = h.requests()[0].0;
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));

    h.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Failed {
                message: "daemon unreachable".into(),
            },
        },
    );
    let screen = h.screen().join("\n");
    assert!(screen.contains("alpha"), "the project list still renders");
    assert!(
        screen.contains("daemon error"),
        "the daemon line reports the error, got: {screen}"
    );

    h.key("i");
    let screen = h.screen().join("\n");
    assert!(screen.contains("jailed"), "diagnostics still render");
    assert!(
        screen.contains("daemon error"),
        "the error still only shows on the daemon line"
    );
}

#[test]
fn legacy_spec_preserves_the_project_arg() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let view = gakode_views::status::create(&arg);
    assert_eq!(view.spec().kind, "status");
    assert_eq!(view.spec().arg, arg);
}

#[test]
fn new_spec_preserves_scope_and_origin() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "scope": "all", "origin": id.as_str() });
    let view = gakode_views::status::create(&arg);
    assert_eq!(view.spec().kind, "status");
    assert_eq!(view.spec().arg, arg);
}

#[test]
fn an_empty_project_arg_opens_the_dashboard_for_all_projects() {
    let arg = serde_json::json!({ "project": "" });
    let view = gakode_views::status::create(&arg);
    assert_eq!(
        view.spec().arg,
        serde_json::json!({ "scope": "all", "origin": null })
    );

    let a = ProjectId::from("p-a");
    let mut h = Harness::new(view, 70, 20);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    let screen = h.screen().join("\n");
    assert!(screen.contains("alpha"), "got: {screen}");
    assert!(!screen.contains("project not found"), "got: {screen}");
}

#[test]
fn modified_keys_do_nothing_in_the_list() {
    let a = ProjectId::from("p-a");
    let b = ProjectId::from("p-b");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    h.overview(overview_with(vec![
        project(&a, "alpha", ProjectState::Ready),
        project(&b, "bravo", ProjectState::Ready),
    ]));
    let before = h.screen();
    for key in ["C-p", "M-p", "C-i", "M-i", "C-RET", "S-RET", "C-j", "C-k"] {
        h.key(key);
        assert!(h.actions().is_empty(), "{key} takes no action");
        assert_eq!(h.screen(), before, "{key} leaves the list unchanged");
    }
}

#[test]
fn modified_keys_do_nothing_in_details() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 5);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    h.key("i");
    h.screen();
    h.key("j");
    let before = h.screen();
    for key in ["C-j", "M-j", "C-k", "M-k", "C-i", "C-p", "C-RET"] {
        h.key(key);
        assert!(h.actions().is_empty(), "{key} takes no action");
        assert_eq!(h.screen(), before, "{key} leaves the details unchanged");
    }
}

fn assert_scroll_is_bounded(h: &mut Harness) {
    let top = h.screen();
    assert!(top[0].contains("alpha"), "got: {top:?}");
    assert!(!top.join("\n").contains("q or Esc to close"));

    for _ in 0..50 {
        h.key("j");
    }
    let bottom = h.screen();
    assert!(
        bottom[4].contains("q or Esc to close"),
        "the last line stops at the bottom of the pane, got: {bottom:?}"
    );

    h.key("k");
    assert_ne!(h.screen(), bottom, "one k scrolls back immediately");

    for _ in 0..50 {
        h.key("k");
    }
    assert_eq!(h.screen(), top);
}

#[test]
fn details_scrolling_stops_at_the_end_of_the_content() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 5);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    h.key("i");
    assert_scroll_is_bounded(&mut h);
}

#[test]
fn legacy_diagnostics_scroll_within_the_content() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "project": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 5);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    assert_scroll_is_bounded(&mut h);
}

#[test]
fn details_that_shrink_while_scrolled_stay_visible() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 5);
    let mut p = project(&a, "alpha", ProjectState::Ready);
    p.warnings = (0..20).map(|i| format!("warning {i}")).collect();
    h.overview(overview_with(vec![p.clone()]));
    h.key("i");
    h.screen();
    for _ in 0..50 {
        h.key("j");
    }
    h.screen();

    p.warnings.clear();
    h.overview(overview_with(vec![p]));
    let screen = h.screen();
    assert!(screen[4].contains("q or Esc to close"), "got: {screen:?}");
}

#[test]
fn the_list_names_its_scope_and_separates_live_rows_from_the_snapshot() {
    let a = ProjectId::from("p-a");
    let b = ProjectId::from("p-b");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    for cols in [24, 70] {
        let mut h = Harness::new(gakode_views::status::create(&arg), cols, 10);
        let tag = h.requests()[0].0;
        h.overview(overview_with(vec![
            project(&a, "alpha", ProjectState::Ready),
            project(&b, "bravo", ProjectState::Ready),
        ]));
        respond_status(&mut h, tag);

        let screen = h.screen().join("\n");
        assert!(screen.contains("live: All projects"), "got: {screen}");
        assert!(screen.contains("(snapshot)"), "got: {screen}");

        h.key("p");
        let screen = h.screen().join("\n");
        assert!(screen.contains("live: alpha"), "got: {screen}");
        assert!(!screen.contains("All projects"), "got: {screen}");

        h.key("p");
        let screen = h.screen().join("\n");
        assert!(screen.contains("live: All projects"), "got: {screen}");
    }
}

#[test]
fn a_short_pane_still_shows_a_row_and_the_scope() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "scope": "all", "origin": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 24, 3);
    h.overview(overview_with(vec![project(
        &a,
        "alpha",
        ProjectState::Ready,
    )]));
    let screen = h.screen();
    assert!(screen[0].contains("alpha"), "got: {screen:?}");
    assert!(screen[1].contains("live: All projects"), "got: {screen:?}");
}

#[test]
fn diagnostics_draw_untrusted_labels_on_one_line_without_control_characters() {
    let a = ProjectId::from("p-a");
    let arg = serde_json::json!({ "project": a.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);
    let tag = h.requests()[0].0;
    let mut p = project(&a, "al\npha", ProjectState::Ready);
    p.mcp = vec![McpStatus {
        name: "bad\u{1b}\nserver".into(),
        ok: false,
        message: Some("line one\nline two".into()),
    }];
    p.warnings = vec!["slow\nshell".into()];
    h.overview(overview_with(vec![p]));
    h.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Failed {
                message: "daemon\ngone".into(),
            },
        },
    );
    let screen = h.screen().join("\n");
    for line in [
        "al pha - ready",
        "mcp bad server: FAILED line one line two",
        "warning: slow shell",
        "daemon gone",
    ] {
        assert!(screen.contains(line), "missing {line:?}, got: {screen}");
    }
    assert!(!screen.contains('\u{1b}'));
}
