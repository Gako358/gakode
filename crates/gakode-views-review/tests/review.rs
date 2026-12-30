use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, McpStatus, Overview, ProjectState, ProjectSummary,
    ToolResult,
};
use gakode_tui::{Action, Harness};
use serde_json::{Value, json};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MOVED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n-old\n+new\n keep\n+later\n@@ -10,1 +10,2 @@\n ctx\n+added\n";
const MULTI_FILE_DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n-old\n+new\n keep\n+later\ndiff --git \"a/docs/old name.txt\" \"b/docs/old name.txt\"\ndeleted file mode 100644\n--- \"a/docs/old name.txt\"\n+++ /dev/null\n@@ -2,2 +0,0 @@\n-erase one\n-erase two\ndiff --git \"a/docs/space name.txt\" \"b/docs/space name renamed.txt\"\nsimilarity index 90%\nrename from docs/space name.txt\nrename to docs/space name renamed.txt\n--- \"a/docs/space name.txt\"\n+++ \"b/docs/space name renamed.txt\"\n@@ -5,1 +5,1 @@\n-old quoted\n+new quoted\n";
const CONTROL_DIFF: &str = "diff --git a/src/\u{1b}bad.rs b/src/\u{1b}bad.rs\n--- a/src/\u{1b}bad.rs\n+++ b/src/\u{1b}bad.rs\n@@ -1,1 +1,1 @@\n-old\u{1b}[31m\n+new\u{1b}[32m\n";

fn project(id: &str, state: ProjectState, ok: bool) -> ProjectSummary {
    ProjectSummary {
        id: id.into(),
        root: "/tmp/proj".into(),
        name: id.into(),
        state,
        jailed: true,
        profile: "github".into(),
        mcp: vec![McpStatus {
            name: "gh".into(),
            ok,
            message: None,
        }],
        warnings: vec![],
        last_used: 0,
    }
}

fn harness(preferred: Option<&str>, cols: u16, rows: u16) -> Harness {
    Harness::new(
        gakode_views_review::create(&json!({
            "project": preferred,
            "repo": "owner/repo",
            "number": 7,
        })),
        cols,
        rows,
    )
}

fn pr_review_harness() -> Harness {
    pr_review_harness_with_size(100, 30)
}

fn pr_review_harness_with_size(cols: u16, rows: u16) -> Harness {
    let mut h = harness(Some("p-1"), cols, rows);
    h.overview(Overview {
        projects: vec![project("p-1", ProjectState::Ready, true)],
        ..Overview::default()
    });
    h.command("pr.review.reload");
    h
}

#[test]
fn routes_only_to_ready_projects_with_working_gh() {
    for (preferred, expected) in [
        (None, "first"),
        (Some("missing"), "first"),
        (Some("closed"), "first"),
        (Some("broken"), "first"),
        (Some("second"), "second"),
    ] {
        let mut h = harness(preferred, 100, 30);
        assert!(h.requests().is_empty());
        let mut other = project("other", ProjectState::Ready, true);
        other.mcp[0].name = "git".into();
        let mut overview = Overview {
            projects: vec![
                project("closed", ProjectState::Closed, true),
                project("broken", ProjectState::Ready, false),
                other,
            ],
            ..Overview::default()
        };
        h.overview(overview.clone());
        h.command("pr.review.reload");
        assert!(h.requests().is_empty());
        assert!(h.screen().join("\n").contains("No ready project with gh"));
        overview.projects.extend([
            project("first", ProjectState::Ready, true),
            project("second", ProjectState::Ready, true),
        ]);
        h.overview(overview);
        h.command("pr.review.reload");
        let requests = h.requests();
        assert_eq!(requests.len(), 1);
        for (_, request) in requests {
            assert!(
                matches!(request, ClientRequest::ProjectTool { project, tool, .. }
                if project.as_str() == expected && tool == "gh__pr_view")
            );
        }
    }
}

fn tool_json(value: Value) -> ClientResult {
    ClientResult::Ok {
        value: ClientResponse::Tool {
            result: ToolResult::text(value.to_string()),
        },
    }
}

fn find_tool_request(requests: &[(u64, ClientRequest)], tool_name: &str) -> (u64, Value) {
    requests
        .iter()
        .find_map(|(tag, req)| match req {
            ClientRequest::ProjectTool { tool, args, .. } if tool == tool_name => {
                Some((*tag, args.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected tool request: {tool_name}"))
}

fn head_result(head: &str) -> ClientResult {
    tool_json(json!({"status":"ok","data":{"headRefOid":head}}))
}

fn diff_result(text: &str) -> ClientResult {
    tool_json(json!({
        "schemaVersion": 1,
        "tool": "pr_diff",
        "status": "ok",
        "exitCode": 0,
        "jsonParsed": false,
        "data": null,
        "error": null,
        "stdout": {
            "text": text,
            "capturedBytes": text.len(),
            "discardedBytes": 0,
            "truncated": false,
            "encodingValid": true
        }
    }))
}

fn respond_with_loaded_pr(h: &mut Harness, head: &str, diff: &str) {
    let load_head = h.requests();
    assert_eq!(load_head.len(), 1, "reload must request head first");
    let (view_tag, view_args) = find_tool_request(&load_head, "gh__pr_view");
    assert_eq!(view_args, json!({"repo":"owner/repo","number":7}));
    h.respond(view_tag, head_result(head));

    let load_diff = h.requests();
    assert_eq!(load_diff.len(), 1, "diff must only start after head loads");
    let (diff_tag, diff_args) = find_tool_request(&load_diff, "gh__pr_diff");
    assert_eq!(diff_args, json!({"repo":"owner/repo","number":7}));
    h.respond(diff_tag, diff_result(diff));

    let verify = h.requests();
    assert_eq!(verify.len(), 1, "must recheck head after loading diff");
    let (verify_tag, verify_args) = find_tool_request(&verify, "gh__pr_view");
    assert_eq!(verify_args, json!({"repo":"owner/repo","number":7}));
    h.respond(verify_tag, head_result(head));
}

#[test]
fn reload_requests_head_then_diff_then_verification_in_order() {
    let mut h = pr_review_harness();

    let first = h.requests();
    assert_eq!(first.len(), 1);
    let (head_tag, _) = find_tool_request(&first, "gh__pr_view");
    h.respond(head_tag, head_result(HEAD));

    let second = h.requests();
    assert_eq!(second.len(), 1);
    let (diff_tag, _) = find_tool_request(&second, "gh__pr_diff");
    h.respond(diff_tag, diff_result(DIFF));

    let third = h.requests();
    assert_eq!(third.len(), 1);
    let (verify_tag, _) = find_tool_request(&third, "gh__pr_view");
    h.respond(verify_tag, head_result(HEAD));

    assert!(h.screen().join("\n").contains("shown head: aaaaaaaa"));
}

fn add_comment(h: &mut Harness, body: &str) {
    h.command("pr.review.comment");
    let actions = h.actions();
    let run = actions
        .into_iter()
        .find_map(|a| match a {
            Action::Prompt { run, .. } => Some(run),
            _ => None,
        })
        .expect("comment command should open a prompt");

    for action in run(body.to_string()) {
        if let Action::Message { value } = action {
            h.message(value);
        }
    }
}

fn confirm_action(h: &mut Harness) -> (String, Value) {
    let (text, yes) = h
        .actions()
        .into_iter()
        .find_map(|a| match a {
            Action::Confirm { text, yes } => Some((text, yes)),
            _ => None,
        })
        .expect("command requires confirmation");
    let [Action::Message { value }] = yes.as_slice() else {
        panic!("expected confirmation message");
    };
    (text, value.clone())
}

fn validate_head(h: &mut Harness, head: &str) {
    let validation = h.requests();
    assert_eq!(validation.len(), 1);
    let (tag, args) = find_tool_request(&validation, "gh__pr_view");
    assert_eq!(args, json!({"repo":"owner/repo", "number":7}));
    h.respond(tag, head_result(head));
}

fn submit_comment_from_review(h: &mut Harness) {
    h.key("C");
    let screen = h.screen().join("\n");
    assert!(screen.contains("Submit"));
    assert!(screen.contains("Enter/s submit"));
    assert!(
        !h.actions()
            .iter()
            .any(|action| matches!(action, Action::Confirm { .. })),
        "draft review should render in-view"
    );
    assert!(
        h.requests().is_empty(),
        "submit waits for explicit confirmation"
    );
    h.key("RET");
}

fn submit(h: &mut Harness, command: &str) {
    if command == "pr.review.submit" {
        submit_comment_from_review(h);
        return;
    }

    h.command(command);
    let (_, yes) = confirm_action(h);
    assert!(h.requests().is_empty(), "must await submit confirmation");
    h.message(yes);
}

#[test]
fn full_scrollable_diff_cursor_targets_selected_lines_across_files() {
    let mut h = pr_review_harness();
    respond_with_loaded_pr(&mut h, HEAD, MULTI_FILE_DIFF);

    let first_screen = h.screen().join("\n");
    assert!(first_screen.contains(">     L     1 -old"));

    h.key("j");
    h.key("j");
    h.key("j");
    let scrolled = h.screen().join("\n");
    assert!(scrolled.contains(">     L     2 -erase one"));

    add_comment(&mut h, "second-file");
    h.key("j");
    h.key("j");
    add_comment(&mut h, "renamed-file");

    submit(&mut h, "pr.review.submit");
    validate_head(&mut h, HEAD);
    let (_, args) = find_tool_request(&h.requests(), "gh__pr_review");
    assert_eq!(args["event"], json!("COMMENT"));
    assert_eq!(args["commitId"], json!(HEAD));
    assert_eq!(
        args["comments"],
        json!([
            {"path":"docs/old name.txt", "line":2, "side":"LEFT", "body":"second-file"},
            {"path":"docs/space name renamed.txt", "line":5, "side":"LEFT", "body":"renamed-file"}
        ])
    );
}

#[test]
fn submit_key_opens_scrollable_draft_review_and_requires_explicit_submit_or_cancel() {
    let mut h = pr_review_harness_with_size(80, 24);
    respond_with_loaded_pr(&mut h, HEAD, DIFF);
    add_comment(
        &mut h,
        "first line\nsecond line that is intentionally much much much much much longer than the viewport width",
    );
    h.key("] h");
    add_comment(&mut h, "last draft marker");

    h.key("C");
    assert!(h.actions().is_empty(), "must not open confirm float");
    assert!(h.requests().is_empty(), "must wait for explicit submit");

    let review = h.screen().join("\n");
    assert!(review.contains("Enter/s submit"));
    assert!(review.contains("first line"));
    assert!(review.contains("second line that is intentionally"));

    for _ in 0..18 {
        h.key("j");
    }
    let scrolled = h.screen().join("\n");
    assert!(scrolled.contains("last draft marker"));

    h.key("ESC");
    assert!(h.requests().is_empty(), "cancel must not submit");

    h.key("C");
    h.key("RET");
    validate_head(&mut h, HEAD);
    let (_, args) = find_tool_request(&h.requests(), "gh__pr_review");
    assert_eq!(args["comments"].as_array().unwrap().len(), 2);
    assert_eq!(
        args["comments"][0]["body"],
        "first line\nsecond line that is intentionally much much much much much longer than the viewport width"
    );
    assert_eq!(args["comments"][1]["body"], "last draft marker");
}

#[test]
fn draft_review_scroll_uses_rendered_height_for_wrapped_unicode_and_multiline_bodies() {
    let mut h = pr_review_harness_with_size(34, 8);
    respond_with_loaded_pr(&mut h, HEAD, DIFF);
    add_comment(
        &mut h,
        "første linje\nemoji 😀😀😀😀😀 with very very very very long text to wrap",
    );
    h.key("] h");
    add_comment(&mut h, "final draft marker");

    h.key("C");
    assert!(!h.screen().join("\n").contains("final draft marker"));

    for _ in 0..80 {
        h.key("j");
        if h.screen().join("\n").contains("final draft marker") {
            break;
        }
    }

    assert!(h.screen().join("\n").contains("final draft marker"));
}

#[test]
fn narrow_draft_scroll_reaches_every_wrapped_row_and_reverses_at_bottom() {
    let mut h = pr_review_harness_with_size(34, 8);
    let path = "src/very/long/directory/with/a/path/that/spans/multiple/rows/lib.rs";
    respond_with_loaded_pr(&mut h, HEAD, &DIFF.replace("src/lib.rs", path));
    let words = "abcdefghijklmnopqr ".repeat(16);
    let wide = format!("{}{}e\u{301}", "x".repeat(31), "界".repeat(35));
    add_comment(&mut h, &format!("{words}\n{wide}"));
    h.key("] h");
    add_comment(&mut h, "final draft marker");

    h.key("C");
    let mut seen = h.screen().concat();
    assert!(!seen.contains("final draft marker"));
    for _ in 0..80 {
        h.key("j");
        seen.push_str(h.screen().last().unwrap());
    }
    let bottom = h.screen();
    assert!(bottom.concat().contains("final draft marker"), "{bottom:?}");
    let content = seen.replace(' ', "");
    assert_eq!(content.matches(path).count(), 2);
    assert!(content.contains(&words.replace(' ', "")));
    assert!(content.contains(&wide));

    h.key("j k");
    let up = h.screen();
    assert_ne!(up, bottom);
    assert_eq!(up[1..], bottom[..7]);
    h.key("j");
    assert_eq!(h.screen(), bottom);
}

#[test]
fn render_sanitizes_remote_text_but_submission_preserves_original_values() {
    let mut h = pr_review_harness_with_size(80, 24);
    respond_with_loaded_pr(&mut h, HEAD, CONTROL_DIFF);

    let screen = h.screen().join("\n");
    assert!(!screen.contains('\u{1b}'));
    assert!(screen.contains("src/bad.rs"));

    add_comment(&mut h, "body\u{1b}[31m");
    submit(&mut h, "pr.review.submit");
    validate_head(&mut h, HEAD);
    let (_, args) = find_tool_request(&h.requests(), "gh__pr_review");
    assert_eq!(args["comments"][0]["path"], "src/\u{1b}bad.rs");
    assert_eq!(args["comments"][0]["body"], "body\u{1b}[31m");
}

#[test]
fn rejects_truncated_diff_and_blocks_submission_until_reload() {
    let mut h = pr_review_harness();
    let requests = h.requests();
    let (view, _) = find_tool_request(&requests, "gh__pr_view");
    h.respond(view, head_result(HEAD));
    let diff_requests = h.requests();
    let (diff, _) = find_tool_request(&diff_requests, "gh__pr_diff");
    h.respond(
        diff,
        tool_json(json!({
            "status":"ok",
            "stdout": {
                "text": DIFF,
                "truncated": true,
                "discardedBytes": 8
            }
        })),
    );

    let screen = h.screen().join("\n");
    assert!(screen.contains("diff output truncated"));

    h.command("pr.review.approve");
    let (_, yes) = confirm_action(&mut h);
    h.message(yes);
    assert!(
        h.requests().is_empty(),
        "diff must be complete before submit"
    );
}

#[test]
fn head_recheck_after_loading_rejects_moved_head() {
    let mut h = pr_review_harness();
    let requests = h.requests();
    let (view_tag, _) = find_tool_request(&requests, "gh__pr_view");
    h.respond(view_tag, head_result(HEAD));
    let diff_requests = h.requests();
    let (diff_tag, _) = find_tool_request(&diff_requests, "gh__pr_diff");
    h.respond(diff_tag, diff_result(DIFF));

    let verify = h.requests();
    let (verify_tag, _) = find_tool_request(&verify, "gh__pr_view");
    h.respond(verify_tag, head_result(MOVED));

    let screen = h.screen().join("\n");
    assert!(screen.contains("head moved while loading"));
    assert!(screen.contains("shown head: (unknown)"));

    h.command("pr.review.approve");
    let (_, yes) = confirm_action(&mut h);
    h.message(yes);
    assert!(
        h.requests().is_empty(),
        "cannot submit against moved load head"
    );
}

const SUBMISSIONS: [(&str, &str); 3] = [
    ("pr.review.submit", "COMMENT"),
    ("pr.review.approve", "APPROVE"),
    ("pr.review.request-changes", "REQUEST_CHANGES"),
];

#[test]
fn all_events_validate_and_consume_only_the_submitted_drafts_once() {
    for (command, event) in SUBMISSIONS {
        let mut h = pr_review_harness();
        respond_with_loaded_pr(&mut h, HEAD, DIFF);
        add_comment(&mut h, "first");
        h.key("] h");
        add_comment(&mut h, "second");

        submit(&mut h, command);

        validate_head(&mut h, HEAD);
        let requests = h.requests();
        assert_eq!(requests.len(), 1);
        let (tag, args) = find_tool_request(&requests, "gh__pr_review");
        assert_eq!(args["event"], event);
        assert_eq!(args["commitId"], HEAD);
        assert_eq!(
            args["comments"],
            json!([
                {"path":"src/lib.rs", "line":1, "side":"LEFT", "body":"first"},
                {"path":"src/lib.rs", "line":11, "body":"second"}
            ])
        );

        add_comment(&mut h, "later");
        h.command("pr.review.submit");
        assert!(h.actions().is_empty(), "review already in flight");
        assert!(h.requests().is_empty(), "review already in flight");

        h.respond(tag, tool_json(json!({"status":"ok","data":{"id":42}})));
        assert!(h.screen().join("\n").contains("drafts: 1"));

        submit(&mut h, "pr.review.submit");
        validate_head(&mut h, HEAD);
        let (next, args) = find_tool_request(&h.requests(), "gh__pr_review");
        assert_eq!(args["comments"].as_array().unwrap().len(), 1);
        assert_eq!(args["comments"][0]["body"], "later");
        h.respond(next, tool_json(json!({"status":"ok","data":{"id":43}})));
        assert!(h.screen().join("\n").contains("drafts: 0"));

        h.command("pr.review.submit");
        assert!(h.actions().is_empty());
        assert!(h.requests().is_empty());
    }
}

#[test]
fn all_events_refuse_and_reload_on_head_move_without_retargeting_drafts() {
    for (command, _) in SUBMISSIONS {
        let mut h = pr_review_harness();
        respond_with_loaded_pr(&mut h, HEAD, DIFF);
        add_comment(&mut h, "old");

        submit(&mut h, command);
        validate_head(&mut h, MOVED);
        assert!(!h.screen().join("\n").contains(HEAD));

        respond_with_loaded_pr(&mut h, MOVED, DIFF);
        assert!(h.screen().join("\n").contains("drafts: 0"));

        add_comment(&mut h, "new");
        submit(&mut h, "pr.review.submit");
        validate_head(&mut h, MOVED);
        let (_, args) = find_tool_request(&h.requests(), "gh__pr_review");
        assert_eq!(args["commitId"], MOVED);
        assert_eq!(args["comments"].as_array().unwrap().len(), 1);
        assert_eq!(args["comments"][0]["body"], "new");
    }
}

#[test]
fn failed_validation_and_review_leave_the_draft_available_for_retry() {
    let mut h = pr_review_harness();
    respond_with_loaded_pr(&mut h, HEAD, DIFF);
    add_comment(&mut h, "retry");

    submit(&mut h, "pr.review.submit");
    let (tag, _) = find_tool_request(&h.requests(), "gh__pr_view");
    h.respond(tag, tool_json(json!({"status":"ok", "data":null})));
    assert!(h.requests().is_empty());

    for failure in [
        tool_json(json!({"status":"execution_error", "data":null})),
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::error("offline"),
            },
        },
    ] {
        submit(&mut h, "pr.review.submit");
        validate_head(&mut h, HEAD);
        let (tag, args) = find_tool_request(&h.requests(), "gh__pr_review");
        assert_eq!(args["comments"][0]["body"], "retry");
        h.respond(tag, failure);
        assert!(h.screen().join("\n").contains("drafts: 1"));
    }
}

#[test]
fn confirmation_and_pending_validation_do_not_survive_a_head_change() {
    let mut h = pr_review_harness();
    respond_with_loaded_pr(&mut h, HEAD, DIFF);

    h.key("a");
    let (_, yes) = confirm_action(&mut h);
    h.key("r");
    let (_, request_changes) = confirm_action(&mut h);
    h.message(request_changes);

    let (tag, _) = find_tool_request(&h.requests(), "gh__pr_view");
    h.command("pr.review.reload");
    respond_with_loaded_pr(&mut h, MOVED, DIFF);
    h.respond(tag, head_result(MOVED));

    h.message(yes);
    assert!(h.requests().is_empty());
}

#[test]
fn hunk_navigation_uses_bracket_h_keys() {
    let mut h = pr_review_harness();
    respond_with_loaded_pr(&mut h, "1234567890abcdef1234567890abcdef12345678", DIFF);

    let first_screen = h.screen().join("\n");
    assert!(
        first_screen.contains(">     L     1 -old"),
        "first commentable line should start selected"
    );

    h.key("] h");
    let second_screen = h.screen().join("\n");
    assert!(
        second_screen.contains("selected: src/lib.rs @@ -10,1 +10,2 @@"),
        "next-hunk navigation should select the second hunk"
    );

    h.key("[ h");
    let third_screen = h.screen().join("\n");
    assert!(
        third_screen.contains("selected: src/lib.rs @@ -1,2 +1,3 @@"),
        "previous-hunk navigation should return to the first hunk"
    );
}
