use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, ExecOutput, McpStatus, Overview, ProjectState,
    ProjectSummary, ToolResult,
};
use gakode_core::ProjectId;
use gakode_tui::{Action, Harness};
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

fn setup_view(width: u16, height: u16) -> (Harness, ProjectId) {
    let id = ProjectId::from("p-1");
    let arg = serde_json::json!({"project": id.as_str(), "number": 42});
    let mut h = Harness::new(gakode_views_pr::pr::create(&arg), width, height);
    h.overview(Overview {
        projects: vec![gh_project(&id)],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });
    (h, id)
}

fn resolve_repo_and_capture_tags(h: &mut Harness, id: &ProjectId) -> (u64, u64, u64) {
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let resolve_tag = requests[0].0;
    assert!(matches!(
        &requests[0].1,
        ClientRequest::ProjectExec { project, argv, .. }
            if project == id
                && argv == &vec!["git", "remote", "get-url", "origin"]
    ));

    h.respond(
        resolve_tag,
        ClientResult::Ok {
            value: ClientResponse::Exec {
                output: ExecOutput {
                    exit_code: Some(0),
                    stdout: "https://github.com/acme/app.git\n".into(),
                    stderr: String::new(),
                    truncated: false,
                },
            },
        },
    );

    let requests = h.requests();
    assert_eq!(requests.len(), 3);
    for (_, req) in &requests {
        let ClientRequest::ProjectTool { tool, args, .. } = req else {
            panic!("expected ProjectTool request");
        };
        assert!(
            ["gh__pr_view", "gh__pr_checks", "gh__pr_threads"].contains(&tool.as_str()),
            "unexpected tool {tool}"
        );
        assert_eq!(args["repo"], "acme/app");
        assert_eq!(args["number"], 42);
    }

    let view_tag = requests
        .iter()
        .find_map(|(tag, req)| match req {
            ClientRequest::ProjectTool { tool, .. } if tool == "gh__pr_view" => Some(*tag),
            _ => None,
        })
        .unwrap();
    let checks_tag = requests
        .iter()
        .find_map(|(tag, req)| match req {
            ClientRequest::ProjectTool { tool, .. } if tool == "gh__pr_checks" => Some(*tag),
            _ => None,
        })
        .unwrap();
    let threads_tag = requests
        .iter()
        .find_map(|(tag, req)| match req {
            ClientRequest::ProjectTool { tool, .. } if tool == "gh__pr_threads" => Some(*tag),
            _ => None,
        })
        .unwrap();

    (view_tag, checks_tag, threads_tag)
}

#[test]
fn pr_view_resolves_repo_from_project_number_loads_description_checks_threads_and_opens_failed_log()
{
    let (mut h, id) = setup_view(110, 40);
    let (view_tag, checks_tag, threads_tag) = resolve_repo_and_capture_tags(&mut h, &id);

    h.respond(
        view_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(include_str!("fixtures/pr_view_ok.json")),
            },
        },
    );
    h.respond(
        checks_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(include_str!("fixtures/pr_checks_ok.json")),
            },
        },
    );
    h.respond(
        threads_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(include_str!("fixtures/pr_threads_ok.json")),
            },
        },
    );

    let screen = h.screen().join("\n");
    assert!(screen.contains("acme/app#42"));
    assert!(screen.contains("Fix parser regression"));
    assert!(screen.contains("head 0123456789abcdef0123456789abcdef01234567"));
    assert!(screen.contains("ci / unit [fail]"));
    assert!(screen.contains("src/pr.rs:88 [open]"));
    assert!(screen.contains("reviewer: Please guard against null"));

    h.key("RET");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let log_tag = requests[0].0;
    match &requests[0].1 {
        ClientRequest::ProjectTool { tool, args, .. } => {
            assert_eq!(tool, "gh__job_log");
            assert_eq!(args["repo"], "acme/app");
            assert_eq!(args["job"], 150304506967_u64);
        }
        other => panic!("expected gh__job_log request, got {other:?}"),
    }

    h.respond(
        log_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(include_str!("fixtures/job_log_ok.json")),
            },
        },
    );
    let screen = h.screen().join("\n");
    assert!(screen.contains("Failed job log"));
    assert!(screen.contains("FAILED tests::parser::parses_url"));

    h.key("r");
    let actions = h.actions();
    assert!(actions.iter().any(|a| {
        matches!(
            a,
            Action::Open { spec, .. }
                if spec.kind == "pr-review"
                    && spec.arg["project"] == id.as_str()
                    && spec.arg["repo"] == "acme/app"
                    && spec.arg["number"] == 42
        )
    }));
}

#[test]
fn pr_view_scrolls_full_sections_and_focuses_failed_log_on_small_terminal() {
    let (mut h, id) = setup_view(70, 9);
    let (view_tag, checks_tag, threads_tag) = resolve_repo_and_capture_tags(&mut h, &id);

    let long_body = (1..=16)
        .map(|n| format!("body line {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let checks = (1..=12)
        .map(|n| {
            json!({
                "name": format!("ci / shard {n:02}"),
                "state": "COMPLETED",
                "bucket": if n == 9 { "fail" } else { "pass" },
                "workflow": "ci",
                "link": format!("https://github.com/acme/app/actions/runs/600/job/{}", 150304506900_u64 + n as u64)
            })
        })
        .collect::<Vec<_>>();
    let threads = (1..=10)
        .map(|n| {
            json!({
                "id": format!("T{n}"),
                "isResolved": false,
                "path": "src/pr.rs",
                "line": 80 + n,
                "comments": {
                    "nodes": [
                        {
                            "author": {"login": "alice"},
                            "body": format!("thread note {n:02}\ncontext {n:02}")
                        },
                        {
                            "author": {"login": "bob"},
                            "body": format!("reply {n:02} line 1\nreply {n:02} line 2")
                        }
                    ]
                }
            })
        })
        .collect::<Vec<_>>();

    let view_payload = json!({
        "schemaVersion": 1,
        "tool": "pr_view",
        "status": "ok",
        "stdout": {"text": ""},
        "stderr": {"text": ""},
        "data": {
            "number": 42,
            "title": "Long form PR",
            "body": long_body,
            "state": "OPEN",
            "author": {"login": "bob"},
            "headRefOid": "0123456789abcdef0123456789abcdef01234567",
            "url": "https://github.com/acme/app/pull/42"
        }
    })
    .to_string();
    let checks_payload = json!({
        "schemaVersion": 1,
        "tool": "pr_checks",
        "status": "ok",
        "stdout": {"text": ""},
        "stderr": {"text": ""},
        "data": checks
    })
    .to_string();
    let threads_payload = json!({
        "schemaVersion": 1,
        "tool": "pr_threads",
        "status": "ok",
        "stdout": {"text": ""},
        "stderr": {"text": ""},
        "data": {
            "data": {
                "repository": {
                    "pullRequest": {
                        "reviews": {"nodes": []},
                        "comments": {"nodes": []},
                        "reviewThreads": {"nodes": threads}
                    }
                }
            }
        }
    })
    .to_string();

    h.respond(
        view_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(&view_payload),
            },
        },
    );
    h.respond(
        checks_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(&checks_payload),
            },
        },
    );
    h.respond(
        threads_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(&threads_payload),
            },
        },
    );

    let first_screen = h.screen().join("\n");
    assert!(
        first_screen.contains("ci / shard 01"),
        "screen was:\n{first_screen}"
    );

    for _ in 0..200 {
        h.key("K");
    }
    let top_screen = h.screen().join("\n");
    assert!(
        top_screen.contains("body line 01"),
        "screen was:\n{top_screen}"
    );

    for _ in 0..18 {
        h.key("J");
    }
    let scrolled = h.screen().join("\n");
    assert!(scrolled.contains("body line 16"), "screen was:\n{scrolled}");

    for _ in 0..220 {
        h.key("J");
    }
    let thread_tail = h.screen().join("\n");
    assert!(
        thread_tail.contains("reply 10 line 2"),
        "screen was:\n{thread_tail}"
    );

    for _ in 0..220 {
        h.key("K");
    }

    for _ in 0..8 {
        h.key("j");
    }

    h.key("RET");
    let requests = h.requests();
    assert_eq!(requests.len(), 1);
    let log_tag = requests[0].0;
    match &requests[0].1 {
        ClientRequest::ProjectTool { tool, args, .. } => {
            assert_eq!(tool, "gh__job_log");
            assert_eq!(args["repo"], "acme/app");
            assert_eq!(args["job"], 150304506909_u64);
        }
        other => panic!("expected gh__job_log request, got {other:?}"),
    }

    let long_log = (1..=12)
        .map(|n| format!("FAILED line {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let log_payload = json!({
        "schemaVersion": 1,
        "tool": "job_log",
        "status": "ok",
        "stdout": {"text": format!("{long_log}\n")}
    })
    .to_string();

    h.respond(
        log_tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text(&log_payload),
            },
        },
    );

    let log_screen = h.screen().join("\n");
    assert!(
        log_screen.contains("Failed job log"),
        "screen was:\n{log_screen}"
    );
    assert!(
        log_screen.contains("FAILED line 01"),
        "screen was:\n{log_screen}"
    );

    for _ in 0..12 {
        h.key("J");
    }
    let deep_log_screen = h.screen().join("\n");
    assert!(
        deep_log_screen.contains("FAILED line 12"),
        "screen was:\n{deep_log_screen}"
    );
}
