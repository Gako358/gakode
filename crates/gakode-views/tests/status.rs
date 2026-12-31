use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, McpStatus, Overview, ProjectState, ProjectSummary,
};
use gakode_core::ProjectId;
use gakode_tui::{Action, Harness};

fn project(id: &ProjectId) -> ProjectSummary {
    ProjectSummary {
        id: id.clone(),
        root: "/tmp/proj".into(),
        name: "proj".into(),
        state: ProjectState::Ready,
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

#[test]
fn shows_project_state_jail_mcp_servers_warnings_and_the_daemon_status_answer() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({ "project": id.as_str() });
    let mut h = Harness::new(gakode_views::status::create(&arg), 70, 20);

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    assert!(matches!(requests[0].1, ClientRequest::Status));
    let tag = requests[0].0;

    h.overview(Overview {
        projects: vec![project(&id)],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });
    let screen = h.screen().join("\n");
    assert!(screen.contains("ready"));
    assert!(screen.contains("jailed"));
    assert!(screen.contains("nix-mcp"));
    assert!(screen.contains("gh-mcp"));
    assert!(screen.contains("FAILED"));
    assert!(screen.contains("connection refused"));
    assert!(screen.contains("dev shell was slow"));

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
