use gakode_contracts::{
    AttentionBody, AttentionItem, ChatState, ChatSummary, McpStatus, Overview, ProjectState,
    ProjectSummary, QuestionOption, Usage,
};
use gakode_core::ProjectId;
use gakode_core::config::ModelRef;
use gakode_tui::{Action, Harness};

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
        cost_usd: None,
        cost_estimated: false,
        auto_edit: false,
        queued: 0,
        turn_started: None,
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
                },
            },
        ],
        terminals: vec![],
    });
    let screen = h.screen().join("\n");
    assert!(
        screen.contains("(2 waiting)"),
        "two pending items show a count, got: {screen}"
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
            },
        }],
        terminals: vec![],
    });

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
