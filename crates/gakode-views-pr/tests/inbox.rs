use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, McpStatus, Overview, ProjectState, ProjectSummary,
    ToolResult,
};
use gakode_core::ProjectId;
use gakode_tui::Harness;
use serde_json::json;

fn gh_project(id: &ProjectId) -> ProjectSummary {
    ProjectSummary {
        id: id.clone(),
        root: "/tmp/proj".into(),
        name: "proj".into(),
        state: ProjectState::Ready,
        jailed: true,
        profile: "github".into(),
        mcp: vec![McpStatus {
            name: "gh".into(),
            ok: true,
            message: None,
        }],
        warnings: vec![],
        last_used: 0,
    }
}

fn inbox_fixture_with_items(count: usize) -> String {
    let pulls = (0..count)
        .map(|idx| {
            json!({
                "number": idx + 1,
                "title": format!("Long item {idx}"),
                "repository": "acme/app",
                "additions": 1,
                "deletions": 1,
                "changedFiles": 1,
                "ciState": if idx % 2 == 0 { "SUCCESS" } else { "FAILURE" },
                "viewerLatestReview": null
            })
        })
        .collect::<Vec<_>>();
    json!({
        "schemaVersion": 1,
        "tool": "pr_inbox",
        "status": "ok",
        "stdout": {"text": ""},
        "stderr": {"text": ""},
        "data": {
            "viewer": "me",
            "truncated": false,
            "pulls": pulls
        }
    })
    .to_string()
}

#[test]
fn inbox_lists_requested_reviews_with_size_ci_and_latest_review() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({"project": id.as_str()});
    let mut h = Harness::new(gakode_views_pr::inbox::create(&arg), 90, 30);

    h.overview(Overview {
        projects: vec![gh_project(&id)],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });

    assert!(h.requests().is_empty());
    h.key("g");

    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let tag = requests[0].0;
    match &requests[0].1 {
        ClientRequest::ProjectTool {
            project,
            tool,
            args,
        } => {
            assert_eq!(project, &id);
            assert_eq!(tool, "gh__pr_inbox");
            assert_eq!(args, &serde_json::json!({}));
        }
        other => panic!("expected ProjectTool request, got {other:?}"),
    }

    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(include_str!("fixtures/pr_inbox_ok.json")),
            },
        },
    );

    let screen = h.screen().join("\n");
    assert!(screen.contains("Review requests for me"));
    assert!(screen.contains("acme/app#42"));
    assert!(screen.contains("+24 -5"));
    assert!(screen.contains("ci failure"));
    assert!(screen.contains("my review commented"));

    h.key("j");
    h.key("RET");
    let actions = h.actions();
    assert!(actions.iter().any(|a| {
        matches!(
            a,
            gakode_tui::Action::Open { spec, .. }
                if spec.kind == "pr"
                    && spec.arg["repo"] == "acme/app"
                    && spec.arg["number"] == 7
        )
    }));
}

#[test]
fn inbox_selection_stays_visible_on_small_terminal() {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({"project": id.as_str()});
    let mut h = Harness::new(gakode_views_pr::inbox::create(&arg), 70, 8);

    h.overview(Overview {
        projects: vec![gh_project(&id)],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });

    h.key("g");
    let tag = h.requests()[0].0;
    let payload = inbox_fixture_with_items(14);
    h.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(&payload),
            },
        },
    );

    for _ in 0..13 {
        h.key("j");
    }

    let screen = h.screen().join("\n");
    assert!(
        screen.contains("acme/app#14 Long item 13"),
        "screen was:\n{screen}"
    );
    assert!(
        screen.contains("+1 -1 · 1 files · ci failure · my review none"),
        "screen was:\n{screen}"
    );
}
