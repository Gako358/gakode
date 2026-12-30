use std::path::PathBuf;

use gakode_contracts::{
    ClientRequest, McpStatus, OpenMode, Overview, ProjectState, ProjectSummary, StartFailure,
    StartFailureKind,
};
use gakode_core::ProjectId;
use gakode_tui::{Action, Harness};

fn project(id: &ProjectId, state: ProjectState) -> ProjectSummary {
    ProjectSummary {
        id: id.clone(),
        root: PathBuf::from("/tmp/proj"),
        name: "proj".into(),
        state,
        jailed: true,
        profile: "github".into(),
        mcp: vec![],
        warnings: vec![],
        last_used: 0,
    }
}

fn overview_with(p: ProjectSummary) -> Overview {
    Overview {
        projects: vec![p],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    }
}

#[test]
fn shows_starting_progress() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::project::create(&arg), 80, 24);
    h.overview(overview_with(project(
        &id,
        ProjectState::Starting {
            since: 0,
            detail: "loading flake".into(),
        },
    )));
    let screen = h.screen().join("\n");
    assert!(screen.contains("loading flake"));
}

#[test]
fn failure_shows_reason_and_offers_unjailed_then_retry_sends_project_open() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::project::create(&arg), 80, 24);
    h.overview(overview_with(project(
        &id,
        ProjectState::Failed {
            failure: StartFailure {
                kind: StartFailureKind::NoFlake,
                message: "no flake.nix".into(),
                can_open_unjailed: true,
            },
        },
    )));
    let screen = h.screen().join("\n");
    assert!(screen.contains("no flake.nix"));
    assert!(screen.contains("open unjailed"));

    h.key("r");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    match &requests[0].1 {
        ClientRequest::ProjectOpen { root, mode } => {
            assert_eq!(root, &PathBuf::from("/tmp/proj"));
            assert!(matches!(mode, OpenMode::Default));
        }
        _ => panic!("expected a ProjectOpen request"),
    }
}

#[test]
fn open_unjailed_asks_for_confirmation_mentioning_the_daemon_socket() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::project::create(&arg), 80, 24);
    h.overview(overview_with(project(&id, ProjectState::Closed)));

    h.key("U");
    let actions = h.actions();
    let confirm = actions.iter().find_map(|a| match a {
        Action::Confirm { text, yes } => Some((text, yes)),
        _ => None,
    });
    let (text, yes) = confirm.expect("expected a confirm action");
    assert!(text.contains("daemon socket"));
    assert_eq!(yes.len(), 1);
}

#[test]
fn ready_project_shows_the_chat_hint() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::project::create(&arg), 80, 24);
    h.overview(overview_with(project(&id, ProjectState::Ready)));
    let screen = h.screen().join("\n");
    assert!(screen.contains("SPC e e: open last or new chat, then i to write"));
}

#[test]
fn a_non_ready_project_does_not_show_the_chat_hint() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::project::create(&arg), 80, 24);
    h.overview(overview_with(project(&id, ProjectState::Closed)));
    let screen = h.screen().join("\n");
    assert!(!screen.contains("SPC e e: open last or new chat, then i to write"));
}

#[test]
fn a_failed_mcp_server_is_listed_and_marked() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::project::create(&arg), 80, 24);
    let mut p = project(&id, ProjectState::Ready);
    p.mcp = vec![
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
    ];
    h.overview(overview_with(p));
    let screen = h.screen().join("\n");
    assert!(screen.contains("nix-mcp"));
    assert!(screen.contains("gh-mcp"));
    assert!(screen.contains("FAILED"));
    assert!(screen.contains("connection refused"));
}
