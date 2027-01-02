use gakode_contracts::{
    AttentionBody, AttentionItem, ChatState, ChatSummary, ClientRequest, McpStatus, Overview,
    ProjectState, ProjectSummary, QuestionOption, TermKind, TermSummary, Usage,
};
use gakode_core::config::ModelRef;
use gakode_core::{AttentionId, ChatId, ProjectId};
use gakode_tui::{Action, Harness, ViewSpec};

fn chat(id: &str, project: &ProjectId, title: &str, state: ChatState, updated: u64) -> ChatSummary {
    ChatSummary {
        id: id.into(),
        project: project.clone(),
        parent: None,
        agent: "lead".into(),
        profile: "github".into(),
        model: ModelRef {
            provider: "github-copilot".into(),
            model: "gpt-6.3-astra".into(),
        },
        variant: None,
        title: title.into(),
        state,
        step: None,
        tasks_done: 0,
        tasks_total: 0,
        usage: Usage::default(),
        context_percent: None,
        context_tokens: None,
        context_limit: None,
        cost_usd: None,
        cost_estimated: false,
        auto_edit: false,
        allow_all: false,
        queued: 0,
        turn_started: None,
        worked_ms: 0,
        last_worked_ms: None,
        updated,
    }
}

fn empty_overview(chats: Vec<ChatSummary>) -> Overview {
    Overview {
        projects: vec![],
        chats,
        attention: vec![],
        terminals: vec![],
    }
}

#[test]
fn an_empty_overview_shows_the_getting_started_hint() {
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(empty_overview(vec![]));
    let screen = h.screen().join("\n");
    assert!(screen.contains("no projects yet: SPC p r adds one, SPC p d finds them"));
}

#[test]
fn a_non_empty_overview_does_not_show_the_getting_started_hint() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(empty_overview(vec![chat(
        "c-idle",
        &project,
        "idle chat",
        ChatState::Idle,
        1,
    )]));
    let screen = h.screen().join("\n");
    assert!(!screen.contains("no projects yet"));
}

#[test]
fn order_of_rows_puts_waiting_first_then_failed_running_idle() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(empty_overview(vec![
        chat("c-idle", &project, "idle chat", ChatState::Idle, 1),
        chat(
            "c-wait",
            &project,
            "waiting chat",
            ChatState::WaitingApproval,
            2,
        ),
        chat("c-run", &project, "running chat", ChatState::Thinking, 3),
        chat(
            "c-fail",
            &project,
            "failed chat",
            ChatState::Failed {
                message: "boom".into(),
            },
            4,
        ),
    ]));
    let screen = h.screen();
    let wait_line = screen
        .iter()
        .position(|l| l.contains("waiting chat"))
        .expect("waiting row");
    let fail_line = screen
        .iter()
        .position(|l| l.contains("failed chat"))
        .expect("failed row");
    let run_line = screen
        .iter()
        .position(|l| l.contains("running chat"))
        .expect("running row");
    let idle_line = screen
        .iter()
        .position(|l| l.contains("idle chat"))
        .expect("idle row");
    assert!(wait_line < fail_line, "waiting must come before failed");
    assert!(fail_line < run_line, "failed must come before running");
    assert!(run_line < idle_line, "running must come before idle");
}

#[test]
fn newest_wins_within_a_group() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(empty_overview(vec![
        chat("c-old", &project, "old idle", ChatState::Idle, 1),
        chat("c-new", &project, "new idle", ChatState::Idle, 2),
    ]));
    let screen = h.screen();
    let old_line = screen
        .iter()
        .position(|l| l.contains("old idle"))
        .expect("old row");
    let new_line = screen
        .iter()
        .position(|l| l.contains("new idle"))
        .expect("new row");
    assert!(
        new_line < old_line,
        "the newest chat in a group renders first"
    );
}

#[test]
fn missing_cost_renders_as_dash() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let mut c = chat("c-1", &project, "no cost chat", ChatState::Idle, 1);
    c.cost_usd = None;
    h.overview(empty_overview(vec![c]));
    let screen = h.screen();
    let line = screen
        .iter()
        .find(|l| l.contains("no cost chat"))
        .expect("row for the chat");
    assert!(
        line.ends_with('-') || line.contains(" -"),
        "missing cost renders as a dash, got: {line}"
    );
}

#[test]
fn estimated_cost_is_marked() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let mut c = chat("c-1", &project, "estimated cost chat", ChatState::Idle, 1);
    c.cost_usd = Some(1.5);
    c.cost_estimated = true;
    h.overview(empty_overview(vec![c]));
    let screen = h.screen();
    let line = screen
        .iter()
        .find(|l| l.contains("estimated cost chat"))
        .expect("row for the chat");
    assert!(
        line.contains("~$1.50"),
        "estimated cost is marked with a tilde, got: {line}"
    );
}

fn with_parent(mut c: ChatSummary, parent: &str) -> ChatSummary {
    c.parent = Some(parent.into());
    c
}

#[test]
fn sub_agents_render_directly_under_their_parent() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let parent = chat("c-parent", &project, "lead", ChatState::Thinking, 10);
    let child = with_parent(
        chat("c-child", &project, "sub-agent", ChatState::Tool, 5),
        "c-parent",
    );
    let other_primary = chat("c-other", &project, "other primary", ChatState::Idle, 1);
    h.overview(empty_overview(vec![parent, child, other_primary]));
    let screen = h.screen();
    let parent_line = screen
        .iter()
        .position(|l| l.contains("lead"))
        .expect("parent row");
    let child_line = screen
        .iter()
        .position(|l| l.contains("sub-agent"))
        .expect("child row");
    let other_line = screen
        .iter()
        .position(|l| l.contains("other primary"))
        .expect("other primary row");
    assert_eq!(
        child_line,
        parent_line + 1,
        "the sub-agent renders immediately after its parent"
    );
    assert!(
        child_line < other_line,
        "the sub-agent stays with its parent, ahead of the next primary chat"
    );
    assert!(
        screen[child_line].starts_with("    "),
        "the sub-agent is indented under its parent"
    );
}

#[test]
fn tokens_and_context_percent_are_shown() {
    let project = ProjectId::from("p-test");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let mut c = chat("c-1", &project, "busy chat", ChatState::Thinking, 1);
    c.usage = Usage {
        input: 4000,
        output: 2000,
        cache_read: 0,
        cache_write: 0,
    };
    c.context_percent = Some(55);
    h.overview(empty_overview(vec![c]));
    let screen = h.screen().join("\n");
    assert!(screen.contains("6.0k tok"), "tokens shown, got: {screen}");
    assert!(
        screen.contains("55%"),
        "context percent shown, got: {screen}"
    );
}

#[test]
fn a_project_with_a_failed_mcp_server_shows_a_failure_badge() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![ProjectSummary {
            id: project.clone(),
            root: "/tmp/proj".into(),
            name: "proj".into(),
            state: ProjectState::Ready,
            jailed: true,
            profile: "github".into(),
            mcp: vec![McpStatus {
                name: "gh-mcp".into(),
                ok: false,
                message: Some("down".into()),
            }],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![],
        attention: vec![],
        terminals: vec![],
    });
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("mcp-fail:1"),
        "mcp failure visible in the overview, got: {screen}"
    );
}

#[test]
fn a_row_with_two_waiting_items_shows_a_count() {
    let project = ProjectId::from("p-1");
    let chat_summary = chat(
        "c-1",
        &project,
        "double wait",
        ChatState::WaitingApproval,
        1,
    );
    let chat_id = chat_summary.id.clone();
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![],
        chats: vec![chat_summary],
        attention: vec![
            AttentionItem {
                id: "a-1".into(),
                project: project.clone(),
                chat: chat_id.clone(),
                root_chat: chat_id.clone(),
                agent: "lead".into(),
                call: "t-1".into(),
                at: 1,
                body: AttentionBody::Approval {
                    tool: "shell_command".into(),
                    args: serde_json::json!({}),
                    preview: None,
                    reason: None,
                },
            },
            AttentionItem {
                id: "a-2".into(),
                project,
                chat: chat_id.clone(),
                root_chat: chat_id,
                agent: "lead".into(),
                call: "t-2".into(),
                at: 2,
                body: AttentionBody::Question {
                    question: "which one?".into(),
                    options: vec![],
                    allow_freeform: true,
                    multiple: false,
                },
            },
        ],
        terminals: vec![],
    });
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("(2 waiting: 1 approval, 1 question)"),
        "two pending items show a count broken down by kind, got: {screen}"
    );
}

#[test]
fn a_single_waiting_item_is_visible_on_the_chat_the_parent_and_the_project() {
    let project_id = ProjectId::from("p-1");
    let parent = chat("c-parent", &project_id, "lead", ChatState::Thinking, 2);
    let child = with_parent(
        chat(
            "c-child",
            &project_id,
            "worker",
            ChatState::WaitingApproval,
            1,
        ),
        "c-parent",
    );
    let child_id = child.id.clone();
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![ProjectSummary {
            id: project_id.clone(),
            root: "/tmp/proj".into(),
            name: "proj".into(),
            state: ProjectState::Ready,
            jailed: true,
            profile: "github".into(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![parent, child],
        attention: vec![approval_item("a-1", &project_id, &child_id, 1)],
        terminals: vec![],
    });
    let screen = h.screen();
    let child_line = screen
        .iter()
        .find(|l| l.contains("worker"))
        .expect("child row");
    let parent_line = screen
        .iter()
        .find(|l| l.contains("lead"))
        .expect("parent row");
    let project_line = screen
        .iter()
        .find(|l| l.contains("proj"))
        .expect("project row");
    assert!(
        child_line.contains("(1 waiting"),
        "a single waiting item is visible on the chat itself, got: {child_line}"
    );
    assert!(
        parent_line.contains("(1 waiting"),
        "a single waiting item is also visible on the parent, got: {parent_line}"
    );
    assert!(
        project_line.contains("(1 waiting"),
        "a single waiting item is also visible on the project, got: {project_line}"
    );
}

#[test]
fn answering_a_question_with_options_shows_a_pick_not_a_free_text_prompt() {
    let project = ProjectId::from("p-1");
    let chat_summary = chat("c-1", &project, "asking", ChatState::WaitingQuestion, 1);
    let chat_id = chat_summary.id.clone();
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(Overview {
        projects: vec![],
        chats: vec![chat_summary],
        attention: vec![AttentionItem {
            id: "a-1".into(),
            project,
            chat: chat_id.clone(),
            root_chat: chat_id,
            agent: "lead".into(),
            call: "t-1".into(),
            at: 1,
            body: AttentionBody::Question {
                question: "continue?".into(),
                options: vec![
                    QuestionOption {
                        label: "yes".into(),
                        description: None,
                    },
                    QuestionOption {
                        label: "no".into(),
                        description: None,
                    },
                ],
                allow_freeform: false,
                multiple: false,
            },
        }],
        terminals: vec![],
    });

    // A render captures the displayed question's id/options for `A` to act on.
    h.screen();
    h.key("A");
    let actions = h.actions();
    let items = actions
        .iter()
        .find_map(|a| match a {
            Action::Pick { items, .. } => Some(items),
            _ => None,
        })
        .expect("expected a pick action for the question's options");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].label, "yes");
    assert_eq!(items[1].label, "no");
}

fn approval_item(id: &str, project: &ProjectId, chat: &ChatId, at: u64) -> AttentionItem {
    AttentionItem {
        id: id.into(),
        project: project.clone(),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: "t-1".into(),
        at,
        body: AttentionBody::Approval {
            tool: "shell_command".into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        },
    }
}

fn question_item(id: &str, project: &ProjectId, chat: &ChatId, at: u64) -> AttentionItem {
    AttentionItem {
        id: id.into(),
        project: project.clone(),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: "t-2".into(),
        at,
        body: AttentionBody::Question {
            question: "continue?".into(),
            options: vec![],
            allow_freeform: true,
            multiple: false,
        },
    }
}

/// The acceptance register's second example: a nested child with both an approval and a
/// question, a running chat with a step and task progress, an idle (recovered) chat and
/// an interrupted chat (the duplicate-project-name/short-id case is covered separately by
/// `chat_rows_show_agent_and_project_name_with_short_id_only_on_duplicate_names`).
#[test]
fn ac2_mixed_states_render_correct_waiting_counts_and_no_invented_progress() {
    let project_a = ProjectId::from("p-a");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        100,
        24,
    );

    // The parent of a child needing approval/question realistically waits on that
    // sub-agent itself; its own WaitingAgents state must not add to the count.
    let root_a = chat(
        "c-root-a",
        &project_a,
        "lead chat",
        ChatState::WaitingAgents,
        1,
    );
    let child = with_parent(
        chat(
            "c-child",
            &project_a,
            "approve and ask",
            ChatState::WaitingApproval,
            5,
        ),
        "c-root-a",
    );
    let child_id = child.id.clone();
    let mut running = chat("c-running", &project_a, "compiling", ChatState::Thinking, 6);
    running.step = Some("Compile".into());
    running.tasks_done = 2;
    running.tasks_total = 5;
    let idle_recovered = chat(
        "c-idle-rec",
        &project_a,
        "recovered idle",
        ChatState::Idle,
        2,
    );
    let interrupted = chat(
        "c-interrupted",
        &project_a,
        "stopped turn",
        ChatState::Interrupted,
        3,
    );

    h.overview(Overview {
        projects: vec![],
        chats: vec![root_a, child, running, idle_recovered, interrupted],
        attention: vec![
            approval_item("a-1", &project_a, &child_id, 1),
            question_item("a-2", &project_a, &child_id, 2),
        ],
        terminals: vec![],
    });

    let screen = h.screen().join("\n");
    assert!(
        screen.contains("(2 waiting: 1 approval, 1 question)"),
        "the two pending items on the child show a count broken down by kind, not 3 \
         (the parent's own WaitingAgents state must not add to the total), got: {screen}"
    );
    assert!(
        screen.contains("(1 waiting on agents)"),
        "the parent's own wait is labelled separately, got: {screen}"
    );
    assert!(
        screen.contains("Compile 2/5"),
        "step and task progress render together, got: {screen}"
    );
    assert!(
        !screen.contains("0/0"),
        "chats that never reported tasks must not show invented progress, got: {screen}"
    );
}

#[test]
fn chat_rows_show_agent_and_project_name_with_short_id_only_on_duplicate_names() {
    let project_a = ProjectId::from("p-a");
    let project_b = ProjectId::from("p-b");
    let project_c = ProjectId::from("p-c");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        100,
        24,
    );
    h.overview(Overview {
        projects: vec![
            ProjectSummary {
                id: project_a.clone(),
                root: "/tmp/a".into(),
                name: "worker".into(),
                state: ProjectState::Ready,
                jailed: true,
                profile: "github".into(),
                mcp: vec![],
                warnings: vec![],
                last_used: 0,
            },
            ProjectSummary {
                id: project_b.clone(),
                root: "/tmp/b".into(),
                name: "worker".into(),
                state: ProjectState::Ready,
                jailed: true,
                profile: "github".into(),
                mcp: vec![],
                warnings: vec![],
                last_used: 0,
            },
            ProjectSummary {
                id: project_c.clone(),
                root: "/tmp/c".into(),
                name: "unique-name".into(),
                state: ProjectState::Ready,
                jailed: true,
                profile: "github".into(),
                mcp: vec![],
                warnings: vec![],
                last_used: 0,
            },
        ],
        chats: vec![
            chat("c-a", &project_a, "chat a", ChatState::Idle, 1),
            chat("c-b", &project_b, "chat b", ChatState::Idle, 1),
            chat("c-c", &project_c, "chat c", ChatState::Idle, 1),
        ],
        attention: vec![],
        terminals: vec![],
    });
    let screen = h.screen();
    let line_a = screen.iter().find(|l| l.contains("chat a")).unwrap();
    let line_b = screen.iter().find(|l| l.contains("chat b")).unwrap();
    let line_c = screen.iter().find(|l| l.contains("chat c")).unwrap();
    assert!(
        line_a.contains("lead"),
        "the agent name is shown, got: {line_a}"
    );
    assert!(
        line_a.contains(&format!("worker ({})", "p-a")),
        "a's duplicate-named project is disambiguated by short id, got: {line_a}"
    );
    assert!(
        line_b.contains(&format!("worker ({})", "p-b")),
        "b's duplicate-named project is disambiguated by short id, got: {line_b}"
    );
    assert!(
        line_c.contains("unique-name") && !line_c.contains("p-c"),
        "a unique project name is not suffixed with an id, got: {line_c}"
    );
}

#[test]
fn live_updates_clear_waiting_badges_when_attention_resolves() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let c = chat(
        "c-1",
        &project,
        "approval chat",
        ChatState::WaitingApproval,
        1,
    );
    let chat_id = c.id.clone();
    h.overview(Overview {
        projects: vec![],
        chats: vec![c],
        attention: vec![
            approval_item("a-1", &project, &chat_id, 1),
            question_item("a-2", &project, &chat_id, 2),
        ],
        terminals: vec![],
    });
    assert!(
        h.screen()
            .join("\n")
            .contains("(2 waiting: 1 approval, 1 question)")
    );

    let resolved = chat("c-1", &project, "approval chat", ChatState::Idle, 2);
    h.overview(empty_overview(vec![resolved]));
    let screen = h.screen().join("\n");
    assert!(
        !screen.contains("waiting"),
        "a resolved chat's badge must clear on the next render, got: {screen}"
    );
}

#[test]
fn orphaned_and_cyclic_children_remain_reachable_exactly_once() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let orphan = with_parent(
        chat("c-orphan", &project, "orphan child", ChatState::Idle, 1),
        "c-missing",
    );
    let cycle_a = with_parent(
        chat("c-cycle-a", &project, "cycle a", ChatState::Idle, 2),
        "c-cycle-b",
    );
    let cycle_b = with_parent(
        chat("c-cycle-b", &project, "cycle b", ChatState::Idle, 3),
        "c-cycle-a",
    );
    h.overview(empty_overview(vec![orphan, cycle_a, cycle_b]));
    let screen = h.screen().join("\n");
    for title in ["orphan child", "cycle a", "cycle b"] {
        assert_eq!(
            screen.matches(title).count(),
            1,
            "{title} must be reachable exactly once, got: {screen}"
        );
    }
}

#[test]
fn selection_survives_reordering_by_stable_id_not_index() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let a = chat("c-a", &project, "chat a", ChatState::Idle, 1);
    let b = chat("c-b", &project, "chat b", ChatState::Idle, 2);
    // "chat b" is newer and renders first; navigate onto "chat a" at row 1.
    h.overview(empty_overview(vec![a.clone(), b.clone()]));
    h.key("j");
    let screen = h.screen();
    let idx = screen
        .iter()
        .position(|l| l.contains("chat a"))
        .expect("chat a row");
    assert!(
        screen[idx].starts_with("> "),
        "chat a is selected, got: {screen:?}"
    );

    // "chat a" becomes the newest; the order flips, but the stable selection must still
    // point at chat a wherever it now renders.
    let mut a2 = a;
    a2.updated = 10;
    h.overview(empty_overview(vec![a2, b]));
    h.key("RET");
    let actions = h.actions();
    let spec = actions
        .iter()
        .find_map(|act| match act {
            Action::Open { spec, .. } => Some(spec.clone()),
            _ => None,
        })
        .expect("Enter opens the selected chat");
    assert_eq!(spec, ViewSpec::chat(&ChatId::from("c-a")));
}

#[test]
fn selection_disarms_when_the_selected_chat_is_deleted() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let a = chat("c-a", &project, "chat a", ChatState::Idle, 1);
    let b = chat("c-b", &project, "chat b", ChatState::Idle, 2);
    h.overview(empty_overview(vec![a, b.clone()]));
    h.key("j"); // selects "chat a" at row 1

    h.overview(empty_overview(vec![b]));
    h.key("RET");
    let actions = h.actions();
    let opened = actions
        .iter()
        .filter(|a| matches!(a, Action::Open { .. }))
        .count();
    assert_eq!(opened, 0, "a vanished selection must not open a stray row");
}

#[test]
fn j_then_d_without_a_render_decides_the_new_rows_own_item() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let first = chat("c-1", &project, "first chat", ChatState::WaitingApproval, 2);
    let second = chat(
        "c-2",
        &project,
        "second chat",
        ChatState::WaitingApproval,
        1,
    );
    let first_id = first.id.clone();
    let second_id = second.id.clone();
    h.overview(Overview {
        projects: vec![],
        chats: vec![first, second],
        attention: vec![
            approval_item("a-first", &project, &first_id, 1),
            approval_item("a-second", &project, &second_id, 2),
        ],
        terminals: vec![],
    });

    h.screen();
    h.key("j");
    h.key("d");
    let (_, req) = h.requests().into_iter().next().expect("a decide request");
    match req {
        ClientRequest::Decide { id, .. } => assert_eq!(
            id,
            AttentionId::from("a-second"),
            "j moved onto the second row; d must decide that row's own item, not the first row's"
        ),
        other => panic!("expected a Decide request, got {other:?}"),
    }
}

#[test]
fn an_approval_action_only_targets_the_id_shown_at_the_last_render() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let c = chat(
        "c-1",
        &project,
        "approval chat",
        ChatState::WaitingApproval,
        1,
    );
    let chat_id = c.id.clone();
    h.overview(Overview {
        projects: vec![],
        chats: vec![c.clone()],
        attention: vec![approval_item("a-old", &project, &chat_id, 1)],
        terminals: vec![],
    });

    // Render once: this captures "a-old" as the displayed approval for the selected row.
    h.screen();
    h.key("a");
    let (_, req) = h.requests().into_iter().next().expect("a decide request");
    match req {
        ClientRequest::Decide { id, .. } => assert_eq!(id, AttentionId::from("a-old")),
        other => panic!("expected a Decide request, got {other:?}"),
    }

    // The approval is replaced by a new one for the same chat, without re-rendering yet.
    h.overview(Overview {
        projects: vec![],
        chats: vec![c],
        attention: vec![approval_item("a-new", &project, &chat_id, 2)],
        terminals: vec![],
    });
    h.key("a");
    assert!(
        h.requests().is_empty(),
        "a stale, already-resolved/replaced id must never be acted on"
    );
    assert!(
        h.actions()
            .iter()
            .any(|a| matches!(a, Action::Notice { .. })),
        "pressing a on a stale selection shows a notice instead of silently doing nothing"
    );

    // Rendering again re-captures the new id; now `a` targets it.
    h.screen();
    h.key("a");
    let (_, req) = h.requests().into_iter().next().expect("a decide request");
    match req {
        ClientRequest::Decide { id, .. } => {
            assert_eq!(
                id,
                AttentionId::from("a-new"),
                "a fresh render arms the new item"
            )
        }
        other => panic!("expected a Decide request, got {other:?}"),
    }
}

#[test]
fn clipping_to_a_small_viewport_only_shows_rows_that_fit() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        24,
        5,
    );
    let chats: Vec<ChatSummary> = (0..10)
        .map(|i| {
            chat(
                &format!("c-{i}"),
                &project,
                &format!("chat {i}"),
                ChatState::Idle,
                i as u64,
            )
        })
        .collect();
    h.overview(empty_overview(chats));
    let screen = h.screen();
    assert_eq!(
        screen.len(),
        5,
        "the harness always reports exactly the configured height"
    );
    let visible_titles = (0..10)
        .filter(|i| screen.iter().any(|l| l.contains(&format!("chat {i}"))))
        .count();
    assert_eq!(
        visible_titles, 5,
        "only one viewport's worth of rows render, got: {screen:?}"
    );
}

#[test]
fn scrolling_keeps_the_selected_row_within_the_viewport() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        24,
        5,
    );
    // Same recency for every chat, so insertion order (0..10) survives the stable sort.
    let chats: Vec<ChatSummary> = (0..10)
        .map(|i| {
            chat(
                &format!("c-{i}"),
                &project,
                &format!("chat {i}"),
                ChatState::Idle,
                0,
            )
        })
        .collect();
    h.overview(empty_overview(chats));
    for _ in 0..8 {
        h.key("j");
    }
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("chat 8"),
        "the row scrolled into view, got: {screen}"
    );
    assert!(
        !screen.contains("chat 0"),
        "a row scrolled past should leave the viewport, got: {screen}"
    );
}

#[test]
fn a_reorder_before_any_navigation_does_not_retarget_the_default_selection() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    let a = chat("c-a", &project, "chat a", ChatState::Idle, 2);
    let b = chat("c-b", &project, "chat b", ChatState::Idle, 1);
    // "chat a" is newer and renders first; the first render pins the default selection
    // to it by stable id, without any j/k ever being pressed.
    h.overview(empty_overview(vec![a.clone(), b.clone()]));
    h.screen();

    // "chat b" becomes the newest and the order flips, still with no navigation.
    let mut b2 = b;
    b2.updated = 10;
    h.overview(empty_overview(vec![a, b2]));
    h.key("RET");
    let actions = h.actions();
    let spec = actions
        .iter()
        .find_map(|act| match act {
            Action::Open { spec, .. } => Some(spec.clone()),
            _ => None,
        })
        .expect("RET opens the originally-shown default row");
    assert_eq!(
        spec,
        ViewSpec::chat(&ChatId::from("c-a")),
        "a reorder before any navigation must not retarget the default selection"
    );
}

#[test]
fn narrow_screens_keep_state_and_progress_visible_despite_a_long_title() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        24,
        5,
    );
    let long_title = "x".repeat(60);
    let mut c = chat("c-1", &project, &long_title, ChatState::Thinking, 1);
    c.step = Some("Compile".into());
    c.tasks_done = 2;
    c.tasks_total = 5;
    h.overview(empty_overview(vec![c]));
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("thinking"),
        "state stays visible at 24 columns, got: {screen}"
    );
    assert!(
        screen.contains("Compile"),
        "the step stays visible at 24 columns, got: {screen}"
    );
    assert!(
        screen.contains("2/5"),
        "task progress stays visible at 24 columns, got: {screen}"
    );
    assert!(
        !screen.contains(&long_title),
        "the long title is truncated away before the important fields, got: {screen}"
    );
}

#[test]
fn project_rows_count_running_waiting_and_failed_separately_from_idle() {
    let project = ProjectId::from("p-1");
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        100,
        24,
    );
    let waiting = chat(
        "c-wait",
        &project,
        "waiting chat",
        ChatState::WaitingApproval,
        1,
    );
    let waiting_id = waiting.id.clone();
    h.overview(Overview {
        projects: vec![ProjectSummary {
            id: project.clone(),
            root: "/tmp/proj".into(),
            name: "proj".into(),
            state: ProjectState::Ready,
            jailed: true,
            profile: "github".into(),
            mcp: vec![],
            warnings: vec![],
            last_used: 0,
        }],
        chats: vec![
            chat("c-run", &project, "running chat", ChatState::Thinking, 1),
            chat("c-idle", &project, "idle chat", ChatState::Idle, 1),
            chat(
                "c-int",
                &project,
                "interrupted chat",
                ChatState::Interrupted,
                1,
            ),
            chat(
                "c-fail",
                &project,
                "failed chat",
                ChatState::Failed {
                    message: "boom".into(),
                },
                1,
            ),
            waiting,
        ],
        attention: vec![approval_item("a-1", &project, &waiting_id, 1)],
        terminals: vec![],
    });
    let screen = h.screen();
    let project_line = screen
        .iter()
        .find(|l| l.contains("proj ["))
        .expect("project row");
    assert!(
        project_line.contains("1 running"),
        "only the thinking chat counts as running (idle/interrupted/failed excluded), got: {project_line}"
    );
    assert!(
        project_line.contains("1 failed"),
        "exactly the failed chat counts as failed, got: {project_line}"
    );
    assert!(
        project_line.contains("(1 waiting: 1 approval)"),
        "waiting is labelled separately from running/failed, got: {project_line}"
    );
}

#[test]
fn a_parent_waiting_on_a_working_sub_agent_shows_no_urgent_count() {
    let project = ProjectId::from("p-1");
    let parent = chat("c-parent", &project, "lead", ChatState::WaitingAgents, 2);
    let child = with_parent(
        chat("c-child", &project, "worker", ChatState::Tool, 1),
        "c-parent",
    );
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        80,
        24,
    );
    h.overview(empty_overview(vec![parent, child]));
    let screen = h.screen();
    let parent_line = screen
        .iter()
        .find(|l| l.contains("lead"))
        .expect("parent row");
    assert!(
        !parent_line.contains("waiting)") && !parent_line.contains("waiting:"),
        "nobody needs to act, so there is no urgent waiting count, got: {parent_line}"
    );
    assert!(
        parent_line.contains("(1 waiting on agents)"),
        "the parent's wait on its working sub-agent is its own, non-urgent label, got: {parent_line}"
    );
}

#[test]
fn failed_chat_rows_print_state_and_waiting_badge_before_the_error_detail() {
    let project = ProjectId::from("p-1");
    let long_error = "x".repeat(200);
    let parent = chat(
        "c-parent",
        &project,
        "parent chat",
        ChatState::Failed {
            message: long_error.clone(),
        },
        2,
    );
    let child = with_parent(
        chat(
            "c-child",
            &project,
            "child chat",
            ChatState::WaitingApproval,
            1,
        ),
        "c-parent",
    );
    let child_id = child.id.clone();
    for cols in [80u16, 24u16] {
        let mut h = Harness::new(
            gakode_views::overview::create(&serde_json::Value::Null),
            cols,
            10,
        );
        h.overview(Overview {
            projects: vec![],
            chats: vec![parent.clone(), child.clone()],
            attention: vec![approval_item("a-1", &project, &child_id, 1)],
            terminals: vec![],
        });
        let screen = h.screen();
        let parent_line = screen
            .iter()
            .find(|l| l.contains("failed"))
            .unwrap_or_else(|| panic!("parent row at {cols} cols, screen: {screen:?}"));
        let badge = if cols >= 60 {
            "1 approval"
        } else {
            "(1 waiting)"
        };
        assert!(
            parent_line.contains(badge),
            "waiting badge visible at {cols} cols, not clipped by the error, got: {parent_line}"
        );
        assert!(
            !parent_line.contains(&long_error),
            "the long error cannot fit at {cols} cols; it must not have displaced the badge, got: {parent_line}"
        );
    }
}

#[test]
fn failed_project_rows_print_state_and_waiting_badge_before_the_error_detail() {
    let project = ProjectId::from("p-1");
    let long_error = "y".repeat(200);
    let waiting = chat(
        "c-wait",
        &project,
        "waiting chat",
        ChatState::WaitingApproval,
        1,
    );
    let waiting_id = waiting.id.clone();
    for cols in [80u16, 24u16] {
        let mut h = Harness::new(
            gakode_views::overview::create(&serde_json::Value::Null),
            cols,
            10,
        );
        h.overview(Overview {
            projects: vec![ProjectSummary {
                id: project.clone(),
                root: "/tmp/proj".into(),
                name: "proj".into(),
                state: ProjectState::Failed {
                    failure: gakode_contracts::StartFailure {
                        kind: gakode_contracts::StartFailureKind::WorkerCrashed,
                        message: long_error.clone(),
                        can_open_unjailed: true,
                    },
                },
                jailed: true,
                profile: "github".into(),
                mcp: vec![],
                warnings: vec![],
                last_used: 0,
            }],
            chats: vec![waiting.clone()],
            attention: vec![approval_item("a-1", &project, &waiting_id, 1)],
            terminals: vec![],
        });
        let screen = h.screen();
        let project_line = screen
            .iter()
            .find(|l| l.contains("proj ["))
            .unwrap_or_else(|| panic!("project row at {cols} cols, screen: {screen:?}"));
        assert!(
            project_line.contains("failed") && project_line.contains("jailed"),
            "the short state and fixed fields are never pushed out by the error, got: {project_line}"
        );
        if cols >= 60 {
            assert!(
                project_line.contains("1 approval"),
                "waiting badge visible at {cols} cols, not clipped by the error, got: {project_line}"
            );
        }
        assert!(
            !project_line.contains(&long_error),
            "the long error cannot fit at {cols} cols; it must not have displaced anything, got: {project_line}"
        );
    }
}

fn project_summary(id: &ProjectId, name: &str) -> ProjectSummary {
    ProjectSummary {
        id: id.clone(),
        root: format!("/tmp/{name}").into(),
        name: name.into(),
        state: ProjectState::Closed,
        jailed: true,
        profile: "github".into(),
        mcp: vec![],
        warnings: vec![],
        last_used: 0,
    }
}

fn select(h: &mut Harness, text: &str) {
    for _ in 0..20 {
        h.key("k");
    }
    for _ in 0..20 {
        if h.screen()
            .iter()
            .any(|l| l.starts_with("> ") && l.contains(text))
        {
            return;
        }
        h.key("j");
    }
    panic!("no row contains {text}: {:?}", h.screen());
}

fn requested(actions: Vec<Action>) -> Vec<ClientRequest> {
    actions
        .into_iter()
        .filter_map(|a| match a {
            Action::Request { req, .. } => Some(req),
            _ => None,
        })
        .collect()
}

/// Project one: a root chat with a sub-agent. Project two: one chat.
fn deletable_overview(state: ChatState) -> Overview {
    let one = ProjectId::from("p-1");
    let two = ProjectId::from("p-2");
    Overview {
        projects: vec![
            project_summary(&one, "alpha"),
            project_summary(&two, "beta"),
        ],
        chats: vec![
            chat("c-root", &one, "root chat", state, 3),
            with_parent(
                chat("c-sub", &one, "sub chat", ChatState::Idle, 2),
                "c-root",
            ),
            chat("c-other", &two, "other chat", ChatState::Idle, 1),
        ],
        attention: vec![],
        terminals: vec![],
    }
}

fn overview_harness(overview: Overview) -> Harness {
    let mut h = Harness::new(
        gakode_views::overview::create(&serde_json::Value::Null),
        100,
        24,
    );
    h.overview(overview);
    h
}

#[test]
fn d_marks_a_chat_with_its_sub_agents_and_x_deletes_it_once() {
    let mut h = overview_harness(deletable_overview(ChatState::Idle));
    select(&mut h, "root chat");
    h.key("d");
    assert!(requested(h.actions()).is_empty(), "d alone deletes nothing");
    let screen = h.screen();
    for (title, marked) in [
        ("root chat", true),
        ("sub chat", true),
        ("other chat", false),
    ] {
        let line = screen.iter().find(|l| l.contains(title)).unwrap();
        assert_eq!(line[2..].starts_with("D "), marked, "got: {line}");
    }

    h.key("x");
    assert_eq!(
        requested(h.actions()),
        vec![ClientRequest::ChatDelete {
            chat: "c-root".into()
        }],
        "the daemon removes the sub-agents of a root chat itself"
    );
    h.key("x");
    assert!(requested(h.actions()).is_empty(), "x clears the marks");
}

#[test]
fn a_second_d_unmarks_and_x_then_deletes_nothing() {
    let mut h = overview_harness(deletable_overview(ChatState::Idle));
    select(&mut h, "root chat");
    h.key("d d x");
    assert!(requested(h.actions()).is_empty());
}

#[test]
fn a_marked_sub_agent_is_deleted_without_its_parent() {
    let mut h = overview_harness(deletable_overview(ChatState::Idle));
    select(&mut h, "sub chat");
    h.key("d x");
    assert_eq!(
        requested(h.actions()),
        vec![ClientRequest::ChatDelete {
            chat: "c-sub".into()
        }]
    );
}

#[test]
fn deleting_an_idle_project_deletes_its_chats_then_forgets_it() {
    let mut h = overview_harness(deletable_overview(ChatState::Idle));
    select(&mut h, "alpha [");
    h.key("d x");
    assert_eq!(
        requested(h.actions()),
        vec![
            ClientRequest::ChatDelete {
                chat: "c-root".into()
            },
            ClientRequest::ProjectForget {
                project: "p-1".into()
            },
        ]
    );
}

#[test]
fn deleting_a_project_with_running_work_asks_first() {
    let mut overview = deletable_overview(ChatState::Thinking);
    overview.terminals = vec![TermSummary {
        id: "t-1".into(),
        project: Some("p-1".into()),
        title: "shell".into(),
        kind: TermKind::Shell,
        exited: None,
    }];
    let mut h = overview_harness(overview);
    select(&mut h, "alpha [");
    h.key("d");
    h.actions();
    h.key("x");
    let mut actions = h.actions();
    assert_eq!(actions.len(), 1);
    let Some(Action::Confirm { text, yes }) = actions.pop() else {
        panic!("expected a confirmation");
    };
    assert!(
        text.contains("Stops 1 running chat and 1 terminal."),
        "got: {text}"
    );
    assert_eq!(
        requested(yes),
        vec![
            ClientRequest::TermClose { term: "t-1".into() },
            ClientRequest::ChatDelete {
                chat: "c-root".into()
            },
            ClientRequest::ProjectForget {
                project: "p-1".into()
            },
        ]
    );
}

#[test]
fn d_on_a_pending_approval_denies_it_and_marks_nothing() {
    let mut overview = deletable_overview(ChatState::WaitingApproval);
    overview.attention = vec![approval_item("a-1", &"p-1".into(), &"c-root".into(), 1)];
    let mut h = overview_harness(overview);
    select(&mut h, "root chat");
    h.key("d");
    assert!(matches!(
        h.requests().as_slice(),
        [(_, ClientRequest::Decide { .. })]
    ));
    h.key("x");
    assert!(requested(h.actions()).is_empty());
}

#[test]
fn a_mark_does_not_survive_its_row_disappearing() {
    let full = deletable_overview(ChatState::Idle);
    let mut h = overview_harness(full.clone());
    select(&mut h, "alpha [");
    h.key("d");
    h.overview(empty_overview(vec![]));
    h.screen();
    h.overview(full);
    h.screen();
    h.key("x");
    assert!(requested(h.actions()).is_empty());
}

#[test]
fn answering_a_multiple_question_opens_its_chat() {
    let mut overview = deletable_overview(ChatState::WaitingQuestion);
    let mut item = question_item("a-1", &"p-1".into(), &"c-root".into(), 1);
    if let AttentionBody::Question { multiple, .. } = &mut item.body {
        *multiple = true;
    }
    overview.attention = vec![item];
    let mut h = overview_harness(overview);
    select(&mut h, "root chat");
    h.key("A");
    assert!(matches!(
        h.actions().as_slice(),
        [Action::Open { spec, .. }] if *spec == ViewSpec::chat(&ChatId::from("c-root"))
    ));
}
