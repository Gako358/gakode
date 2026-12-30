use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, ExecOutput, TermKind};
use gakode_core::ProjectId;
use gakode_tui::{Action, Harness};

#[test]
fn files_mode_lists_rg_files_and_filters_as_you_type() {
    let project = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": project.as_str(), "mode": "files" });
    let mut h = Harness::new(gakode_views::find::create(&arg), 60, 20);

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let ClientRequest::ProjectExec { argv, .. } = &requests[0].1 else {
        panic!("expected a ProjectExec request");
    };
    assert_eq!(argv, &vec!["rg".to_string(), "--files".to_string()]);
    let tag = requests[0].0;

    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: "src/lib.rs\nsrc/main.rs\nREADME.md\n".into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        },
    );
    let screen = h.screen().join("\n");
    assert!(screen.contains("src/lib.rs"));
    assert!(screen.contains("src/main.rs"));
    assert!(screen.contains("README.md"));

    h.key("m");
    h.key("a");
    h.key("i");
    let screen = h.screen().join("\n");
    assert!(screen.contains("src/main.rs"), "main.rs matches 'mai'");
    assert!(
        !screen.contains("src/lib.rs"),
        "lib.rs no longer matches 'mai'"
    );
    assert!(
        !screen.contains("README.md"),
        "README.md no longer matches 'mai'"
    );
}

#[test]
fn enter_opens_the_selected_file_in_neovim_and_closes_the_float() {
    let project = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": project.as_str(), "mode": "files" });
    let mut h = Harness::new(gakode_views::find::create(&arg), 60, 20);
    let tag = h.requests()[0].0;
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: "src/lib.rs\n".into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        },
    );
    h.overview(gakode_contracts::Overview {
        projects: vec![gakode_contracts::ProjectSummary {
            id: project.clone(),
            root: "/tmp/proj".into(),
            name: "proj".into(),
            state: gakode_contracts::ProjectState::Ready,
            jailed: true,
            profile: "github".into(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });

    h.key("RET");
    let actions = h.actions();
    assert!(actions.iter().any(|a| matches!(a, Action::CloseWindow)));
    let open = actions.iter().find_map(|a| match a {
        Action::Request {
            req: ClientRequest::TermOpen { open },
            ..
        } => Some(open),
        _ => None,
    });
    let open = open.expect("expected a TermOpen action");
    assert!(
        matches!(&open.kind, TermKind::Editor { path: Some(p), line: None } if p.ends_with("src/lib.rs"))
    );
}

#[test]
fn text_mode_runs_rg_with_the_typed_query_and_opens_at_the_matched_line() {
    let project = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": project.as_str(), "mode": "text" });
    let mut h = Harness::new(gakode_views::find::create(&arg), 60, 20);
    assert!(h.requests().is_empty(), "no query yet, nothing to search");

    h.key("x");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let ClientRequest::ProjectExec { argv, .. } = &requests[0].1 else {
        panic!("expected a ProjectExec request");
    };
    assert!(argv.contains(&"-e".to_string()));
    assert_eq!(argv.last(), Some(&"x".to_string()));
    let tag = requests[0].0;

    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: "src/lib.rs:12:5:fn example() {\n".into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        },
    );
    h.overview(gakode_contracts::Overview {
        projects: vec![gakode_contracts::ProjectSummary {
            id: project.clone(),
            root: "/tmp/proj".into(),
            name: "proj".into(),
            state: gakode_contracts::ProjectState::Ready,
            jailed: true,
            profile: "github".into(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });

    h.key("RET");
    let actions = h.actions();
    let open = actions
        .iter()
        .find_map(|a| match a {
            Action::Request {
                req: ClientRequest::TermOpen { open },
                ..
            } => Some(open),
            _ => None,
        })
        .expect("expected a TermOpen action");
    assert!(
        matches!(&open.kind, TermKind::Editor { path: Some(p), line: Some(12) } if p.ends_with("src/lib.rs"))
    );
}
