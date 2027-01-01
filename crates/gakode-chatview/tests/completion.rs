use std::path::PathBuf;

use gakode_chatview::ChatView;
use gakode_contracts::testing::chat_summary;
use gakode_contracts::{
    AgentInfo, AgentMode, Catalog, ChatChange, ChatPush, ChatSnapshot, ChatState, ChatSummary,
    ClientRequest, ClientResponse, ClientResult, CommandInfo, ExecOutput, NoticeLevel, Overview,
    Part, ProjectState, ProjectSummary, Push, ServiceError,
};
use gakode_core::{ChatId, ProjectId};
use gakode_tui::{Action, Harness};

fn empty_snapshot(summary: ChatSummary) -> ChatSnapshot {
    ChatSnapshot {
        summary,
        records: Vec::new(),
        more_before: None,
        live_text: String::new(),
        live_reasoning: String::new(),
    }
}

/// `ChatView` only learns its project from a `Reset` push or an overview push.
fn chat_with_project(id: &str) -> (Harness, ChatId, ProjectId) {
    let chat = ChatId::from(id);
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = chat_summary(id, ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    (harness, chat, project)
}

fn chat_with_project_and_overview(
    id: &str,
    jailed: bool,
    root: &str,
) -> (Harness, ChatId, ProjectId) {
    let (mut harness, chat, project) = chat_with_project(id);
    harness.overview(Overview {
        projects: vec![ProjectSummary {
            id: project.clone(),
            root: PathBuf::from(root),
            name: "proj".into(),
            state: ProjectState::Ready,
            jailed,
            profile: "github".into(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });
    (harness, chat, project)
}

/// Types `text` into the prompt one key at a time (the `Harness::key` grammar only accepts
/// single-character or named tokens), entering Insert mode first. A space becomes `SPC` and
/// a newline becomes a plain `RET` (which `TextBuffer` inserts as text in Insert mode, never
/// submits).
fn type_text(harness: &mut Harness, text: &str) {
    harness.key("i");
    let tokens: Vec<String> = text
        .chars()
        .map(|c| match c {
            ' ' => "SPC".to_string(),
            '\n' => "RET".to_string(),
            c => c.to_string(),
        })
        .collect();
    harness.key(&tokens.join(" "));
}

fn sent_text(actions: &[Action]) -> Option<String> {
    actions.iter().find_map(|a| match a {
        Action::Request {
            req: ClientRequest::ChatSend { input, .. },
            ..
        } => input.iter().find_map(|p| match p {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        }),
        _ => None,
    })
}

fn notice(actions: &[Action], level: NoticeLevel) -> Option<String> {
    actions.iter().find_map(|a| match a {
        Action::Notice { level: l, text } if *l == level => Some(text.clone()),
        _ => None,
    })
}

fn confirm_text(actions: &[Action]) -> Option<String> {
    actions.iter().find_map(|a| match a {
        Action::Confirm { text, .. } => Some(text.clone()),
        _ => None,
    })
}

fn exec_request(requests: &[(u64, ClientRequest)]) -> Option<u64> {
    requests
        .iter()
        .find_map(|(tag, req)| matches!(req, ClientRequest::ProjectExec { .. }).then_some(*tag))
}

fn exec_ok(stdout: &str) -> ClientResult {
    ClientResult::Ok {
        value: ClientResponse::Exec {
            output: ExecOutput {
                exit_code: Some(0),
                stdout: stdout.into(),
                stderr: String::new(),
                truncated: false,
            },
        },
    }
}

#[test]
fn commands_completion_list_narrows_and_accepts_via_ret_or_tab() {
    let chat = ChatId::from("c-cmd-list");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    type_text(&mut harness, "/a");
    harness.key("TAB");
    let screen = harness.screen().join("\n");
    for label in [
        "/agent",
        "/add-file",
        "/attach-image",
        "/auto-edit",
        "/allow-all",
    ] {
        assert!(
            screen.contains(label),
            "expected {label} in the list, got:\n{screen}"
        );
    }

    harness.key("g");
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("Switch agent"),
        "narrowing to /ag must keep agent"
    );
    for other in [
        "Add a file to the prompt",
        "Attach an image",
        "Toggle automatic edits",
        "Toggle allow all actions",
    ] {
        assert!(
            !screen.contains(other),
            "narrowing to /ag must drop {other}, got:\n{screen}"
        );
    }

    harness.key("RET");
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("/agent "),
        "RET must accept the narrowed match, got:\n{screen}"
    );

    // A single match on the initial TAB is inserted directly, without a list.
    let chat2 = ChatId::from("c-cmd-single");
    let mut harness2 = Harness::new(Box::new(ChatView::new(chat2)), 80, 24);
    type_text(&mut harness2, "/auto");
    harness2.key("TAB");
    let screen2 = harness2.screen().join("\n");
    assert!(
        screen2.contains("/auto-edit "),
        "a unique prefix must be inserted directly, got:\n{screen2}"
    );
    assert!(
        !screen2.contains("Toggle automatic edits"),
        "a direct single-match insert must not show a list, got:\n{screen2}"
    );
}

const A_PREFIX_BUILTINS: [&str; 5] = [
    "/add-file ",
    "/agent ",
    "/allow-all ",
    "/attach-image ",
    "/auto-edit ",
];

fn accepted_name(screen: &str) -> &'static str {
    A_PREFIX_BUILTINS
        .iter()
        .copied()
        .find(|name| screen.contains(name))
        .unwrap_or_else(|| {
            panic!("expected one of the '/a' builtins to be inserted, got:\n{screen}")
        })
}

#[test]
fn completion_arrow_and_ctrl_keys_move_the_selection_symmetrically() {
    let base = {
        let mut h = Harness::new(Box::new(ChatView::new(ChatId::from("c-move-base"))), 80, 24);
        type_text(&mut h, "/a");
        h.key("TAB");
        h.key("RET");
        accepted_name(&h.screen().join("\n"))
    };

    let moved_by_ctrl_n = {
        let mut h = Harness::new(Box::new(ChatView::new(ChatId::from("c-move-ctrl"))), 80, 24);
        type_text(&mut h, "/a");
        h.key("TAB");
        h.key("C-n");
        h.key("RET");
        accepted_name(&h.screen().join("\n"))
    };
    assert_ne!(
        base, moved_by_ctrl_n,
        "C-n must change which item RET accepts"
    );

    let down_then_up = {
        let mut h = Harness::new(
            Box::new(ChatView::new(ChatId::from("c-move-down-up"))),
            80,
            24,
        );
        type_text(&mut h, "/a");
        h.key("TAB");
        h.key("Down");
        h.key("Up");
        h.key("RET");
        accepted_name(&h.screen().join("\n"))
    };
    assert_eq!(base, down_then_up, "Up must undo Down");

    let ctrl_n_then_ctrl_p = {
        let mut h = Harness::new(Box::new(ChatView::new(ChatId::from("c-move-n-p"))), 80, 24);
        type_text(&mut h, "/a");
        h.key("TAB");
        h.key("C-n");
        h.key("C-p");
        h.key("RET");
        accepted_name(&h.screen().join("\n"))
    };
    assert_eq!(base, ctrl_n_then_ctrl_p, "C-p must undo C-n");
}

#[test]
fn completion_esc_closes_only_the_list_and_stays_in_insert() {
    let mut harness = Harness::new(Box::new(ChatView::new(ChatId::from("c-esc-list"))), 80, 24);
    type_text(&mut harness, "/a");
    harness.key("TAB");
    assert!(harness.screen().join("\n").contains("/agent"));

    harness.key("ESC");
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("Switch agent"),
        "ESC must close the list, got:\n{screen}"
    );

    // Still in Insert mode: typing appends to the draft instead of narrowing a list.
    harness.key("x y z 1 2 3");
    harness.key("ESC");
    harness.key("RET");
    let actions = harness.actions();
    assert_eq!(sent_text(&actions).as_deref(), Some("/axyz123"));
    assert!(notice(&actions, NoticeLevel::Warn).is_none());
}

#[test]
fn agents_and_profiles_completion_insert_the_single_match() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-agent-complete"))),
        80,
        24,
    );
    harness.catalog(Catalog {
        agents: vec![
            AgentInfo {
                name: "lead".into(),
                mode: AgentMode::Primary,
                description: "Lead agent".into(),
            },
            AgentInfo {
                name: "helper".into(),
                mode: AgentMode::Subagent,
                description: String::new(),
            },
        ],
        profiles: vec!["private".into()],
        ..Default::default()
    });
    type_text(&mut harness, "/agent ");
    harness.key("TAB");
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("/agent lead"),
        "the only primary agent must be inserted, got:\n{screen}"
    );

    let mut harness2 = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-profile-complete"))),
        80,
        24,
    );
    harness2.catalog(Catalog {
        profiles: vec!["private".into()],
        ..Default::default()
    });
    type_text(&mut harness2, "/profile ");
    harness2.key("TAB");
    let screen2 = harness2.screen().join("\n");
    assert!(
        screen2.contains("/profile private"),
        "the only profile must be inserted, got:\n{screen2}"
    );
}

#[test]
fn completion_literal_tab_and_two_consecutive_tabs_insert_tab_characters() {
    // `send_prompt` trims the draft's leading/trailing whitespace, so the tab must sit in
    // the middle of the sent text (right after a space, where there is also no word before
    // the cursor) to prove it was actually inserted rather than just discarded by the trim.
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-tab-literal"))),
        80,
        24,
    );
    harness.key("i");
    harness.key("h i SPC");
    harness.key("TAB");
    harness.key("b y e");
    harness.key("ESC");
    harness.key("RET");
    let text = sent_text(&harness.actions()).expect("expected a ChatSend request");
    assert_eq!(
        text, "hi \tbye",
        "TAB with no word before the cursor inserts a tab"
    );

    let mut harness2 = Harness::new(Box::new(ChatView::new(ChatId::from("c-tab-twice"))), 80, 24);
    harness2.key("i");
    harness2.key("h i SPC");
    harness2.key("TAB");
    harness2.key("TAB");
    harness2.key("b y e");
    harness2.key("ESC");
    harness2.key("RET");
    let text2 = sent_text(&harness2.actions()).expect("expected a ChatSend request");
    assert_eq!(
        text2, "hi \t\tbye",
        "two consecutive TABs must each insert their own tab"
    );
}

#[test]
fn path_completion_inserts_only_the_path_with_or_without_a_leading_at() {
    for draft in ["src/ma", "@src/ma"] {
        let (mut harness, _chat, _project) = chat_with_project("c-path-complete");
        type_text(&mut harness, draft);
        harness.key("TAB");
        let tag = exec_request(&harness.requests()).expect("expected a ProjectExec request");
        harness.respond(tag, exec_ok("src/main.rs\n"));
        harness.key("ESC");
        harness.key("RET");
        let text = sent_text(&harness.actions()).expect("expected a ChatSend request");
        assert_eq!(
            text.trim_end(),
            "src/main.rs",
            "completing {draft} must insert only the path"
        );
        assert!(!text.contains('@'), "the @ must never be inserted");
    }
}

#[test]
fn completion_of_a_builtin_path_argument_inserts_only_the_path() {
    for (draft, word, file, expected) in [
        (
            "/add-file @src/ma",
            "src/ma",
            "src/main.rs",
            "/add-file src/main.rs",
        ),
        (
            "/attach-image ./",
            "",
            "assets/shot.png",
            "/attach-image assets/shot.png",
        ),
    ] {
        let (mut harness, _chat, _project) = chat_with_project("c-builtin-path");
        type_text(&mut harness, draft);
        harness.key("TAB");
        let (tag, searched) = harness
            .requests()
            .into_iter()
            .find_map(|(tag, req)| match req {
                ClientRequest::ProjectExec { argv, .. } => Some((tag, argv.last().cloned())),
                _ => None,
            })
            .expect("expected a ProjectExec request");
        assert_eq!(searched.as_deref(), Some(word), "searched word for {draft}");

        harness.respond(tag, exec_ok(&format!("{file}\n")));
        let screen = harness.screen().join("\n");
        assert!(screen.contains(expected), "{draft} got:\n{screen}");
    }
}

#[test]
fn completion_a_capped_file_list_asks_again_when_narrowed() {
    let (mut harness, _chat, _project) = chat_with_project("c-capped-list");
    type_text(&mut harness, "file");
    harness.key("TAB");
    let tag1 = exec_request(&harness.requests()).expect("expected a ProjectExec request");
    // Exactly 200 complete, non-truncated lines are already "not complete" (the rg pipeline
    // caps at `head -n 200`); two of them match the typed word, the other 198 pad the count
    // without matching it.
    let mut stdout = String::new();
    stdout.push_str("filea.rs\nfileb.rs\n");
    for n in 0..198 {
        stdout.push_str(&format!("line{n}.rs\n"));
    }
    harness.respond(tag1, exec_ok(&stdout));
    let screen = harness.screen().join("\n");
    assert!(screen.contains("filea.rs") && screen.contains("fileb.rs"));

    harness.key("a");
    let tag2 = exec_request(&harness.requests())
        .expect("narrowing an incomplete list must ask the worker again");
    harness.respond(tag2, exec_ok("filea.rs\n"));
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("filea.rs"),
        "the re-requested complete match must be offered, got:\n{screen}"
    );
}

#[test]
fn completion_file_names_with_control_characters_or_replacement_char_are_not_offered() {
    let (mut harness, _chat, _project) = chat_with_project("c-control-chars");
    type_text(&mut harness, "widget");
    harness.key("TAB");
    let tag = exec_request(&harness.requests()).expect("expected a ProjectExec request");
    harness.respond(
        tag,
        exec_ok("widgetgood1.rs\nwidget\x01bad.rs\nwidgetgood2.rs\nwidget\u{FFFD}bad2.rs\n"),
    );
    let screen = harness.screen().join("\n");
    assert!(screen.contains("widgetgood1.rs"));
    assert!(screen.contains("widgetgood2.rs"));
    assert!(
        !screen.contains("bad.rs"),
        "control characters must drop the name, got:\n{screen}"
    );
    assert!(
        !screen.contains("bad2.rs"),
        "U+FFFD must drop the name, got:\n{screen}"
    );
}

#[test]
fn completion_late_response_after_an_edit_is_ignored() {
    let (mut harness, _chat, _project) = chat_with_project("c-late-edit");
    type_text(&mut harness, "src");
    harness.key("TAB");
    let tag = exec_request(&harness.requests()).expect("expected a ProjectExec request");

    harness.key("x");
    harness.respond(tag, exec_ok("src/main.rs\n"));
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("srcx"),
        "the edit must survive, got:\n{screen}"
    );
    assert!(
        !screen.contains("src/main.rs"),
        "a response to a request cancelled by an edit must change nothing, got:\n{screen}"
    );
}

#[test]
fn completion_late_response_after_a_cursor_move_is_ignored() {
    let (mut harness, _chat, _project) = chat_with_project("c-late-cursor");
    type_text(&mut harness, "src");
    harness.key("TAB");
    let tag = exec_request(&harness.requests()).expect("expected a ProjectExec request");

    harness.key("Left");
    harness.respond(tag, exec_ok("src/main.rs\n"));
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("src/main.rs"),
        "a response to a request cancelled by a cursor move must change nothing, got:\n{screen}"
    );
}

#[test]
fn completion_late_response_after_esc_is_ignored() {
    let (mut harness, _chat, _project) = chat_with_project("c-late-esc");
    type_text(&mut harness, "src");
    harness.key("TAB");
    let tag = exec_request(&harness.requests()).expect("expected a ProjectExec request");

    harness.key("ESC");
    harness.respond(tag, exec_ok("src/main.rs\n"));
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("src/main.rs"),
        "a response to a request cancelled by ESC must change nothing, got:\n{screen}"
    );
}

#[test]
fn completion_late_response_to_a_superseded_tab_is_ignored() {
    let (mut harness, _chat, _project) = chat_with_project("c-late-tab");
    type_text(&mut harness, "src");
    harness.key("TAB");
    let stale_tag = exec_request(&harness.requests()).expect("expected a ProjectExec request");

    harness.key("TAB");
    let fresh_tag =
        exec_request(&harness.requests()).expect("a newer TAB must issue a fresh request");
    assert_ne!(stale_tag, fresh_tag);

    harness.respond(stale_tag, exec_ok("src/main.rs\n"));
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("src/main.rs"),
        "the superseded response must change nothing, got:\n{screen}"
    );

    harness.respond(fresh_tag, exec_ok("src/main.rs\n"));
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("src/main.rs"),
        "the fresh request's own response must still apply, got:\n{screen}"
    );
}

#[test]
fn completion_c_c_tab_c_c_does_not_stop_the_turn() {
    let mut harness = Harness::new(Box::new(ChatView::new(ChatId::from("c-cc-tab-cc"))), 80, 24);
    harness.key("i");
    harness.key("C-c");
    harness.key("TAB");
    harness.key("C-c");
    let actions = harness.actions();
    assert!(
        !actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCancel { .. },
                ..
            }
        )),
        "a TAB between the two C-c presses must reset the pending stop"
    );
}

#[test]
fn undo_after_a_completion_restores_the_typed_text_in_one_step() {
    let mut harness = Harness::new(Box::new(ChatView::new(ChatId::from("c-undo"))), 80, 24);
    type_text(&mut harness, "/comp");
    harness.key("TAB");
    assert!(harness.screen().join("\n").contains("/compact"));

    harness.key("ESC");
    harness.key("u");
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("comp"),
        "one undo after ESC must revert the typing and the completion together, got:\n{screen}"
    );
}

#[test]
fn completion_user_command_with_the_same_name_as_a_builtin_wins() {
    let mut harness = Harness::new(Box::new(ChatView::new(ChatId::from("c-shadow"))), 80, 24);
    harness.catalog(Catalog {
        commands: vec![CommandInfo {
            name: "stop".into(),
            description: "Custom stop".into(),
        }],
        ..Default::default()
    });
    type_text(&mut harness, "/stop");
    harness.key("C-RET");
    let actions = harness.actions();
    assert_eq!(sent_text(&actions).as_deref(), Some("/stop"));
    assert!(
        !actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCancel { .. },
                ..
            }
        )),
        "a catalog command of the same name must win over the built-in"
    );
}

#[test]
fn completion_builtin_no_argument_commands_warn_and_keep_the_draft_when_given_one() {
    for name in [
        "compact",
        "stop",
        "new",
        "find",
        "auto-edit",
        "allow-all",
        "delete",
    ] {
        let mut harness = Harness::new(Box::new(ChatView::new(ChatId::from("c-noarg"))), 80, 24);
        type_text(&mut harness, &format!("/{name} something"));
        harness.key("C-RET");
        let actions = harness.actions();
        assert_eq!(
            notice(&actions, NoticeLevel::Warn).as_deref(),
            Some(format!("/{name} takes no argument").as_str()),
            "/{name} with an argument must warn"
        );
        assert!(
            sent_text(&actions).is_none(),
            "/{name} must not be sent as a chat message"
        );
        let screen = harness.screen().join("\n");
        assert!(
            screen.contains(&format!("/{name} something")),
            "/{name}'s draft must survive, got:\n{screen}"
        );
    }
}

#[test]
fn completion_builtin_compact_and_stop_without_an_argument_run_immediately() {
    let chat = ChatId::from("c-compact-builtin");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    type_text(&mut harness, "/compact");
    harness.key("C-RET");
    assert!(harness.actions().iter().any(|a| matches!(
        a,
        Action::Request { req: ClientRequest::ChatCompact { chat: c }, .. } if *c == chat
    )));

    let chat2 = ChatId::from("c-stop-builtin");
    let mut harness2 = Harness::new(Box::new(ChatView::new(chat2.clone())), 80, 24);
    type_text(&mut harness2, "/stop");
    harness2.key("C-RET");
    assert!(harness2.actions().iter().any(|a| matches!(
        a,
        Action::Request { req: ClientRequest::ChatCancel { chat: c }, .. } if *c == chat2
    )));
}

#[test]
fn completion_builtin_new_and_find_without_an_argument_dispatch_as_commands() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-new-builtin"))),
        80,
        24,
    );
    type_text(&mut harness, "/new");
    harness.key("C-RET");
    assert!(
        harness
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Command { id } if id == "chat.new"))
    );

    let mut harness2 = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-find-builtin"))),
        80,
        24,
    );
    type_text(&mut harness2, "/find");
    harness2.key("C-RET");
    assert!(
        harness2
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Command { id } if id == "chat.find"))
    );
}

#[test]
fn completion_builtin_auto_edit_and_allow_all_follow_the_jailed_confirmation_rule() {
    let (mut jailed, chat, _project) =
        chat_with_project_and_overview("c-auto-edit-builtin", true, "/tmp/gakode-test");
    type_text(&mut jailed, "/auto-edit");
    jailed.key("C-RET");
    let actions = jailed.actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::Request {
            req: ClientRequest::ChatUpdate {
                chat: c,
                change: ChatChange::AutoEdit { on: true },
            },
            ..
        } if *c == chat
    )));

    let (mut unjailed, _chat, _project) =
        chat_with_project_and_overview("c-allow-all-builtin", false, "/tmp/gakode-test");
    type_text(&mut unjailed, "/allow-all");
    unjailed.key("C-RET");
    let actions = unjailed.actions();
    assert_eq!(
        confirm_text(&actions).as_deref(),
        Some(
            "Allow every action without asking? This project is unjailed, so its agents can run any command as you."
        )
    );
    assert!(!actions.iter().any(|a| matches!(a, Action::Request { .. })));
}

#[test]
fn completion_builtin_delete_without_an_argument_asks_for_confirmation() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-delete-builtin"))),
        80,
        24,
    );
    type_text(&mut harness, "/delete");
    harness.key("C-RET");
    assert_eq!(
        confirm_text(&harness.actions()).as_deref(),
        Some("Delete this chat?")
    );
}

#[test]
fn completion_builtin_agent_switches_with_a_known_name_or_warns_for_unknown() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-agent-builtin"))),
        80,
        24,
    );
    harness.catalog(Catalog {
        agents: vec![AgentInfo {
            name: "lead".into(),
            mode: AgentMode::Primary,
            description: String::new(),
        }],
        ..Default::default()
    });
    type_text(&mut harness, "/agent lead");
    harness.key("C-RET");
    assert!(harness.actions().iter().any(|a| matches!(
        a,
        Action::Request {
            req: ClientRequest::ChatUpdate { change: ChatChange::Agent { agent }, .. },
            ..
        } if agent == "lead"
    )));

    let mut harness2 = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-agent-unknown"))),
        80,
        24,
    );
    type_text(&mut harness2, "/agent bogus");
    harness2.key("C-RET");
    let actions = harness2.actions();
    assert_eq!(
        notice(&actions, NoticeLevel::Warn).as_deref(),
        Some("unknown agent: bogus")
    );
    assert!(harness2.screen().join("\n").contains("/agent bogus"));
}

#[test]
fn completion_builtin_agent_without_an_argument_opens_the_agent_picker() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-agent-pick"))),
        80,
        24,
    );
    harness.catalog(Catalog {
        agents: vec![AgentInfo {
            name: "lead".into(),
            mode: AgentMode::Primary,
            description: String::new(),
        }],
        ..Default::default()
    });
    type_text(&mut harness, "/agent");
    harness.key("C-RET");
    assert!(
        harness
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Pick { title, .. } if title == "Agent"))
    );
}

#[test]
fn completion_builtin_profile_switches_or_warns_and_offers_a_new_chat_on_engine_change() {
    let (mut harness, _chat, project) = chat_with_project("c-profile-builtin");
    harness.catalog(Catalog {
        profiles: vec!["private".into()],
        ..Default::default()
    });
    type_text(&mut harness, "/profile private");
    harness.key("C-RET");
    let requests = harness.requests();
    let tag = requests
        .iter()
        .find_map(|(tag, req)| {
            matches!(
                req,
                ClientRequest::ChatUpdate {
                    change: ChatChange::Profile { .. },
                    ..
                }
            )
            .then_some(*tag)
        })
        .expect("expected a ChatUpdate Profile request");
    harness.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::EngineChange,
        },
    );
    let offered = harness.actions().iter().any(|a| {
        matches!(a, Action::Confirm { yes, .. } if yes.iter().any(|y| matches!(
            y,
            Action::Request { req: ClientRequest::ChatCreate { new }, .. }
                if new.project == project && new.profile.as_deref() == Some("private")
        )))
    });
    assert!(offered, "an engine change must offer a new chat");

    let mut harness2 = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-profile-unknown"))),
        80,
        24,
    );
    type_text(&mut harness2, "/profile bogus");
    harness2.key("C-RET");
    assert_eq!(
        notice(&harness2.actions(), NoticeLevel::Warn).as_deref(),
        Some("unknown profile: bogus")
    );
}

#[test]
fn completion_builtin_profile_without_an_argument_opens_the_profile_picker() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-profile-pick"))),
        80,
        24,
    );
    harness.catalog(Catalog {
        profiles: vec!["private".into()],
        ..Default::default()
    });
    type_text(&mut harness, "/profile");
    harness.key("C-RET");
    assert!(
        harness
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Pick { title, .. } if title == "Profile"))
    );
}

#[test]
fn completion_builtin_rename_with_without_and_multiline_arguments() {
    let mut harness = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-rename-builtin"))),
        80,
        24,
    );
    type_text(&mut harness, "/rename New Title");
    harness.key("C-RET");
    assert!(harness.actions().iter().any(|a| matches!(
        a,
        Action::Request {
            req: ClientRequest::ChatUpdate { change: ChatChange::Title { title }, .. },
            ..
        } if title == "New Title"
    )));

    let mut harness2 = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-rename-pick"))),
        80,
        24,
    );
    type_text(&mut harness2, "/rename");
    harness2.key("C-RET");
    assert!(
        harness2
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Prompt { label, .. } if label == "Rename chat"))
    );

    let mut harness3 = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-rename-multiline"))),
        80,
        24,
    );
    harness3.key("i / r e n a m e SPC f o o RET b a r");
    harness3.key("C-RET");
    let actions = harness3.actions();
    assert_eq!(
        notice(&actions, NoticeLevel::Warn).as_deref(),
        Some("/rename takes one line")
    );
    let screen = harness3.screen().join("\n");
    assert!(
        screen.contains("foo") && screen.contains("bar"),
        "got:\n{screen}"
    );
}

#[test]
fn completion_builtin_add_file_with_without_argument_and_without_a_project() {
    let (mut harness, _chat, project) = chat_with_project("c-add-file-builtin");
    type_text(&mut harness, "/add-file src/a.rs");
    harness.key("C-RET");
    assert!(harness.requests().iter().any(|(_, req)| matches!(
        req,
        ClientRequest::ProjectTool { project: p, tool, args }
            if *p == project && tool == "gakode__read_file" && args["path"] == "src/a.rs"
    )));

    let mut no_project = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-add-file-no-project"))),
        80,
        24,
    );
    type_text(&mut no_project, "/add-file src/a.rs");
    no_project.key("C-RET");
    let actions = no_project.actions();
    assert_eq!(
        notice(&actions, NoticeLevel::Error).as_deref(),
        Some("no project for this chat")
    );
    assert!(
        no_project
            .screen()
            .join("\n")
            .contains("/add-file src/a.rs")
    );

    let mut no_arg = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-add-file-pick"))),
        80,
        24,
    );
    type_text(&mut no_arg, "/add-file");
    no_arg.key("C-RET");
    assert!(
        no_arg
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Prompt { label, .. } if label == "Add file to prompt"))
    );
}

#[tokio::test]
async fn completion_builtin_attach_image_with_without_argument_project_and_slot_rules() {
    // Wide enough that the prompt's border title (which the pending-image chip is appended
    // to) is not clipped before the joined project-root path ends.
    let chat = ChatId::from("c-attach-image-builtin");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 200, 24);
    let summary = chat_summary("c-attach-image-builtin", ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    harness.overview(Overview {
        projects: vec![ProjectSummary {
            id: project.clone(),
            root: PathBuf::from("/tmp/gakode-test"),
            name: "proj".into(),
            state: ProjectState::Ready,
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
    type_text(&mut harness, "/attach-image shot.png");
    harness.key("C-RET");
    let screen = harness.screen().join("\n");
    assert!(screen.contains("[image: loading"), "got:\n{screen}");
    assert!(
        screen.contains("/tmp/gakode-test/shot.png"),
        "the argument must resolve against the project root, got:\n{screen}"
    );

    // The slot is now taken: a second attempt must warn and keep both the draft and the
    // original staged image untouched.
    type_text(&mut harness, "/attach-image other.png");
    harness.key("C-RET");
    let actions = harness.actions();
    assert_eq!(
        notice(&actions, NoticeLevel::Warn).as_deref(),
        Some("Remove the current image first (e x)")
    );
    let screen = harness.screen().join("\n");
    assert!(screen.contains("/attach-image other.png"), "got:\n{screen}");
    assert!(screen.contains("shot.png"), "got:\n{screen}");
    assert!(!screen.contains("other.png]"), "got:\n{screen}");

    // Unlike /add-file, /attach-image has no project of its own to read through: without a
    // project, `project_root` is simply empty, so the argument attaches as a bare relative
    // path.
    let mut no_project = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-attach-image-no-project"))),
        80,
        24,
    );
    type_text(&mut no_project, "/attach-image shot.png");
    no_project.key("C-RET");
    assert!(
        no_project
            .screen()
            .join("\n")
            .contains("[image: loading shot.png")
    );

    let mut no_arg = Harness::new(
        Box::new(ChatView::new(ChatId::from("c-attach-image-pick"))),
        80,
        24,
    );
    type_text(&mut no_arg, "/attach-image");
    no_arg.key("C-RET");
    assert!(
        no_arg
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Prompt { label, .. } if label == "Attach image (path)"))
    );
}

/// The smallest valid PNG (1x1, 8-bit grayscale).
const MINIMAL_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3A, 0x7E, 0x9B,
    0x55, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x01, 0x48, 0xAF, 0xA4, 0x71, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

#[tokio::test]
async fn completion_stop_during_a_pending_image_send_keeps_the_staged_image() {
    let (mut harness, chat, _project) =
        chat_with_project_and_overview("c-stop-pending-image", true, "/tmp/gakode-test");
    let path = std::env::temp_dir().join(format!("gakode-stop-{}.png", std::process::id()));
    std::fs::write(&path, MINIMAL_PNG).expect("write the PNG fixture");
    type_text(
        &mut harness,
        &format!("/attach-image {}", path.to_str().expect("UTF-8 temp path")),
    );
    harness.key("C-RET");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while harness.screen().join("\n").contains("[image: loading") {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the image must finish loading");
    std::fs::remove_file(&path).ok();

    harness.key("C-RET");
    assert!(
        harness.requests().iter().any(|(_, req)| matches!(
            req,
            ClientRequest::ChatSend { input, .. } if matches!(input[..], [Part::Image { .. }])
        )),
        "the image must be sent"
    );

    type_text(&mut harness, "/stop");
    harness.key("C-RET");
    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::Request { req: ClientRequest::ChatCancel { chat: c }, .. } if *c == chat
    )));
    assert_eq!(notice(&actions, NoticeLevel::Warn), None);
    assert!(
        harness.screen().join("\n").contains("[image: "),
        "/stop must keep the staged image"
    );

    type_text(&mut harness, "more");
    harness.key("C-RET");
    assert_eq!(
        notice(&harness.actions(), NoticeLevel::Warn).as_deref(),
        Some("still sending"),
        "the image send must still be pending"
    );
}
