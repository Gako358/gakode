use gakode_chatview::ChatView;

use gakode_contracts::testing::{chat_summary, project_summary};
use gakode_contracts::{
    ChatPush, ChatSnapshot, ChatState, ChatSummary, ClientRequest, ClientResponse, ClientResult,
    LiveEvent, LogBody, LogRecord, McpStatus, Overview, Part, Priority, ProjectState, Push,
    QueuedPrompt, TaskBoard, TaskItem, TaskStatus,
};
use gakode_core::ChatId;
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

fn reset(chat: &ChatId, summary: ChatSummary) -> Push {
    Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    }
}

fn live(chat: &ChatId, event: LiveEvent) -> Push {
    Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live { event },
    }
}

fn prompt(id: u64, text: &str, images: u32) -> QueuedPrompt {
    QueuedPrompt {
        id,
        text: text.to_string(),
        images,
    }
}

fn screen_text(lines: &[String]) -> String {
    lines.join("\n")
}

#[test]
fn waiting_prompts_are_listed_above_the_input() {
    let chat = ChatId::from("c-queue");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(&chat, chat_summary("c-queue", ChatState::Responding)));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(1, "finish the thing", 0)],
        },
    ));
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("Queued: finish the thing"), "{screen}");
    assert!(screen.contains("[-]"), "{screen}");
    assert!(screen.contains("SPC e u edit"), "{screen}");
    assert!(screen.contains("SPC e d remove"), "{screen}");
}

#[test]
fn editing_a_waiting_prompt_restores_text_and_image() {
    let chat = ChatId::from("c-edit");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(&chat, chat_summary("c-edit", ChatState::Responding)));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(7, "do the thing", 1)],
        },
    ));
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    let (tag, _) = requests
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { id, .. } if *id == 7))
        .expect("a ChatTakeQueued request was sent for the only waiting prompt");
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Parts {
                parts: vec![
                    Part::Text {
                        text: "do the thing".into(),
                    },
                    Part::Image {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                ],
            },
        },
    );
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("do the thing"), "{screen}");
    assert!(screen.contains("queued image"), "{screen}");
}

#[test]
fn editing_is_refused_while_a_draft_exists() {
    let chat = ChatId::from("c-refuse");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-refuse", ChatState::Responding),
    ));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(3, "later", 0)],
        },
    ));
    harness.key("i");
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    assert!(
        !requests
            .iter()
            .any(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. })),
        "must not take the queued prompt while a draft is being edited"
    );
    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(a, Action::Notice { .. })));

    // Typing more and returning all the way to the transcript (ESC ESC) leaves `editing`
    // false, but the draft itself is still in the buffer.
    harness.key("h i ESC ESC");
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    assert!(
        !requests
            .iter()
            .any(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. })),
        "must not overwrite a draft left in the buffer after returning to the transcript"
    );
    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(a, Action::Notice { .. })));
}

#[test]
fn a_draft_typed_meanwhile_sends_the_prompt_back() {
    let chat = ChatId::from("c-meanwhile");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-meanwhile", ChatState::Responding),
    ));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(9, "later", 0)],
        },
    ));
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    let (tag, _) = requests
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. }))
        .expect("a ChatTakeQueued request was sent");
    // A draft starts only after the request for the slot has already gone out, and is left
    // in the buffer after returning all the way to the transcript (ESC ESC), so `editing` is
    // false again by the time the response arrives.
    harness.key("i h i ESC ESC");
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Parts {
                parts: vec![Part::Text {
                    text: "later".into(),
                }],
            },
        },
    );
    let actions = harness.actions();
    let sent_back = actions.iter().any(|a| {
        matches!(
            a,
            Action::Request { req: ClientRequest::ChatSend { input, .. }, .. }
                if input == &vec![Part::Text { text: "later".into() }]
        )
    });
    assert!(
        sent_back,
        "the taken prompt must be sent back instead of being lost"
    );
    assert!(actions.iter().any(|a| matches!(a, Action::Notice { .. })));
    assert!(
        screen_text(&harness.screen()).contains("> hi"),
        "the draft typed meanwhile must survive untouched"
    );
}

#[test]
fn a_reset_clears_waiting_prompts() {
    let chat = ChatId::from("c-reset");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(&chat, chat_summary("c-reset", ChatState::Responding)));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(1, "one", 0)],
        },
    ));
    assert!(screen_text(&harness.screen()).contains("Queued"));
    harness.push(reset(&chat, chat_summary("c-reset", ChatState::Idle)));
    assert!(!screen_text(&harness.screen()).contains("Queued"));
}

fn task_item(id: u32, subject: &str, status: TaskStatus) -> TaskItem {
    TaskItem {
        id,
        subject: subject.to_string(),
        description: None,
        priority: Priority::Medium,
        status,
        blocked_by: Vec::new(),
    }
}

#[test]
fn the_task_widget_opens_and_closes() {
    let chat = ChatId::from("c-tasks");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut summary = chat_summary("c-tasks", ChatState::Idle);
    summary.tasks_done = 1;
    summary.tasks_total = 2;
    let board = TaskBoard {
        tasks: vec![
            task_item(1, "write the plan", TaskStatus::Done),
            task_item(2, "ship it", TaskStatus::InProgress),
        ],
        active_summary: None,
    };
    let snapshot = ChatSnapshot {
        summary,
        records: vec![LogRecord {
            v: 1,
            seq: 1,
            at: 1,
            body: LogBody::Tasks { board },
        }],
        more_before: None,
        live_text: String::new(),
        live_reasoning: String::new(),
    };
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    let collapsed = screen_text(&harness.screen());
    assert!(collapsed.contains("(1/2)"), "{collapsed}");
    assert!(!collapsed.contains("write the plan"), "{collapsed}");

    harness.command("chat.toggle-tasks");
    let opened = screen_text(&harness.screen());
    assert!(opened.contains("- [x] write the plan"), "{opened}");
    assert!(opened.contains("- [ ] ship it"), "{opened}");

    harness.command("chat.toggle-tasks");
    let closed = screen_text(&harness.screen());
    assert!(!closed.contains("write the plan"), "{closed}");
}

#[test]
fn a_task_subject_and_a_waiting_prompt_escape_bidi_and_zero_width_characters() {
    let chat = ChatId::from("c-invisible");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut summary = chat_summary("c-invisible", ChatState::Idle);
    summary.tasks_done = 0;
    summary.tasks_total = 1;
    let board = TaskBoard {
        tasks: vec![task_item(
            1,
            "deploy\u{202e}it\u{200b}now",
            TaskStatus::InProgress,
        )],
        active_summary: None,
    };
    let snapshot = ChatSnapshot {
        summary,
        records: vec![LogRecord {
            v: 1,
            seq: 1,
            at: 1,
            body: LogBody::Tasks { board },
        }],
        more_before: None,
        live_text: String::new(),
        live_reasoning: String::new(),
    };
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(1, "later\u{202e}today\u{200b}soon", 0)],
        },
    ));

    let screen = screen_text(&harness.screen());
    assert!(!screen.contains('\u{202e}'), "{screen}");
    assert!(!screen.contains('\u{200b}'), "{screen}");
    assert!(screen.contains("deploy<U+202E>it<U+200B>now"), "{screen}");
    assert!(
        screen.contains("later<U+202E>today<U+200B>soon"),
        "{screen}"
    );
}

#[test]
fn no_loaded_board_shows_only_the_count() {
    let chat = ChatId::from("c-no-board");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut summary = chat_summary("c-no-board", ChatState::Idle);
    summary.tasks_done = 1;
    summary.tasks_total = 4;
    harness.push(reset(&chat, summary));
    let before = screen_text(&harness.screen());
    assert!(before.contains("Tasks"), "{before}");
    assert!(before.contains("(1/4)"), "{before}");
    harness.command("chat.toggle-tasks");
    let after = screen_text(&harness.screen());
    assert_eq!(
        before, after,
        "there is nothing to open without a loaded task board"
    );
}

#[test]
fn progress_uses_the_running_tool_not_the_task_summary() {
    let chat = ChatId::from("c-progress");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut summary = chat_summary("c-progress", ChatState::Tool);
    summary.step = Some("wrong label".into());
    harness.push(reset(&chat, summary));
    harness.push(live(
        &chat,
        LiveEvent::ToolRunning {
            call: gakode_core::CallId::new(),
            name: "read_file".into(),
            detail: "Reading lib.rs".into(),
        },
    ));
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("Reading lib.rs"), "{screen}");
    assert!(!screen.contains("wrong label"), "{screen}");
}

#[test]
fn a_running_label_with_control_characters_is_drawn_on_one_line() {
    let chat = ChatId::from("c-control-chars");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-control-chars", ChatState::Tool),
    ));
    harness.push(live(
        &chat,
        LiveEvent::ToolRunning {
            call: gakode_core::CallId::new(),
            name: "read_file".into(),
            detail: "Reading\u{1b}a.rs\nmore".into(),
        },
    ));
    let screen = harness.screen();
    // The transcript shows its own copy of the same (now sanitized) label with nothing after
    // it; the footer's progress row is the only one with the spinner's dots glued right onto
    // the label, so "more." (not "more ") picks out the footer specifically.
    let row = screen
        .iter()
        .find(|l| l.contains("more."))
        .unwrap_or_else(|| panic!("expected the footer's progress line on screen: {screen:?}"));
    assert!(!row.contains('\u{1b}'), "{row:?}");
    // Control characters are dropped outright, so the ESC leaves no gap; the newline becomes
    // a single space.
    assert!(row.contains("Readinga.rs more"), "{row:?}");
}

#[test]
fn mcps_shows_failed_and_running() {
    let chat = ChatId::from("c-mcp");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut project = project_summary("p-mcp", ProjectState::Ready);
    project.mcp = vec![
        McpStatus {
            name: "a".into(),
            ok: false,
            message: None,
        },
        McpStatus {
            name: "b".into(),
            ok: true,
            message: None,
        },
        McpStatus {
            name: "c".into(),
            ok: true,
            message: None,
        },
    ];
    let mut summary = chat_summary("c-mcp", ChatState::Idle);
    summary.project = project.id.clone();
    harness.overview(Overview {
        projects: vec![project],
        chats: vec![summary.clone()],
        attention: Vec::new(),
        terminals: Vec::new(),
    });
    harness.push(reset(&chat, summary));
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("mcps:1/2"), "{screen}");
}

#[test]
fn a_failed_chat_is_marked_in_the_header() {
    let chat = ChatId::from("c-failed");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary(
            "c-failed",
            ChatState::Failed {
                message: "boom".into(),
            },
        ),
    ));
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("failed"), "{screen}");
}

#[test]
fn mcps_shows_a_plain_count_when_nothing_failed() {
    let chat = ChatId::from("c-mcp-ok");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut project = project_summary("p-mcp-ok", ProjectState::Ready);
    project.mcp = vec![
        McpStatus {
            name: "a".into(),
            ok: true,
            message: None,
        },
        McpStatus {
            name: "b".into(),
            ok: true,
            message: None,
        },
    ];
    let mut summary = chat_summary("c-mcp-ok", ChatState::Idle);
    summary.project = project.id.clone();
    harness.overview(Overview {
        projects: vec![project],
        chats: vec![summary.clone()],
        attention: Vec::new(),
        terminals: Vec::new(),
    });
    harness.push(reset(&chat, summary));
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("mcps:2"), "{screen}");
}

#[test]
fn a_reset_during_a_take_does_not_lose_the_prompt() {
    let chat = ChatId::from("c-reset-mid-take");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-reset-mid-take", ChatState::Responding),
    ));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(4, "keep me", 0)],
        },
    ));
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    let (tag, _) = requests
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. }))
        .expect("a ChatTakeQueued request was sent");

    // The chat resets (e.g. a reconnect) while the take is still in flight.
    harness.push(reset(
        &chat,
        chat_summary("c-reset-mid-take", ChatState::Idle),
    ));

    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Parts {
                parts: vec![Part::Text {
                    text: "keep me".into(),
                }],
            },
        },
    );
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("keep me"), "{screen}");
}

#[test]
fn a_second_edit_while_one_is_in_flight_is_refused() {
    let chat = ChatId::from("c-double-edit");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-double-edit", ChatState::Responding),
    ));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(5, "only one", 0)],
        },
    ));
    harness.command("chat.edit-queued");
    let first = harness.requests();
    let (tag, _) = first
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. }))
        .expect("a ChatTakeQueued request was sent");

    harness.command("chat.edit-queued");
    let second = harness.requests();
    assert!(
        second
            .iter()
            .all(|(_, req)| !matches!(req, ClientRequest::ChatTakeQueued { .. })),
        "a second take must not overwrite the first while it is in flight: {second:?}"
    );
    assert!(
        harness
            .actions()
            .iter()
            .any(|a| matches!(a, Action::Notice { .. })),
        "the refusal must still be reported"
    );

    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Parts {
                parts: vec![Part::Text {
                    text: "only one".into(),
                }],
            },
        },
    );
    let screen = screen_text(&harness.screen());
    assert!(screen.contains("only one"), "{screen}");
}

#[test]
fn an_unsupported_part_is_sent_back_instead_of_lost() {
    let chat = ChatId::from("c-unsupported-part");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-unsupported-part", ChatState::Responding),
    ));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(6, "later", 0)],
        },
    ));
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    let (tag, _) = requests
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. }))
        .expect("a ChatTakeQueued request was sent");
    let parts = vec![
        Part::Text {
            text: "later".into(),
        },
        Part::Reasoning {
            text: "hidden".into(),
            opaque: None,
        },
    ];
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Parts {
                parts: parts.clone(),
            },
        },
    );
    let actions = harness.actions();
    let sent_back = actions.iter().any(|a| {
        matches!(
            a,
            Action::Request { req: ClientRequest::ChatSend { input, .. }, .. }
                if input == &parts
        )
    });
    assert!(
        sent_back,
        "a part this view cannot restore must be sent back whole, not dropped"
    );
    assert!(actions.iter().any(|a| matches!(a, Action::Notice { .. })));
    assert!(!screen_text(&harness.screen()).contains("hidden"));
}

#[test]
fn more_than_one_image_is_sent_back_instead_of_lost() {
    let chat = ChatId::from("c-two-images");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(
        &chat,
        chat_summary("c-two-images", ChatState::Responding),
    ));
    harness.push(live(
        &chat,
        LiveEvent::Queue {
            items: vec![prompt(8, "pics", 0)],
        },
    ));
    harness.command("chat.edit-queued");
    let requests = harness.requests();
    let (tag, _) = requests
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatTakeQueued { .. }))
        .expect("a ChatTakeQueued request was sent");
    let parts = vec![
        Part::Image {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        },
        Part::Image {
            media_type: "image/png".into(),
            data: "BBBB".into(),
        },
    ];
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Parts {
                parts: parts.clone(),
            },
        },
    );
    let actions = harness.actions();
    let sent_back = actions.iter().any(|a| {
        matches!(
            a,
            Action::Request { req: ClientRequest::ChatSend { input, .. }, .. }
                if input == &parts
        )
    });
    assert!(
        sent_back,
        "more than one image must be sent back whole, not dropped"
    );
}

const MINIMAL_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3A, 0x7E, 0x9B,
    0x55, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x01, 0x48, 0xAF, 0xA4, 0x71, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn write_temp_png(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "gakode-chatview-footer-{label}-{}-{nanos}.png",
        std::process::id()
    ));
    std::fs::write(&path, MINIMAL_PNG).expect("write a real temp PNG fixture");
    path
}

fn prompt_run(actions: Vec<Action>) -> Option<Box<dyn FnOnce(String) -> Vec<Action> + Send>> {
    for action in actions {
        if let Action::Prompt { run, .. } = action {
            return Some(run);
        }
    }
    None
}

/// Same `Action::Prompt` -> `run` -> `Action::Message` routing the real app uses once its
/// path-entry float closes, then waits for the real `attachment::prepare` compose job to
/// resolve.
async fn attach_image_path_and_wait(harness: &mut Harness, path: &std::path::Path) {
    harness.command("chat.attach-image");
    let run = prompt_run(harness.actions()).expect("expected a prompt action");
    let followups = run(path.to_str().unwrap().to_string());
    let mut value = None;
    for action in followups {
        if let Action::Message { value: v } = action {
            value = Some(v);
            break;
        }
    }
    harness.message(value.expect("expected a message action"));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if !harness.screen().join("\n").contains("[image: loading") {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("the compose job did not resolve in time");
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_staged_image_is_named_in_the_rule_line_while_typing() {
    let chat = ChatId::from("c-image-rule");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(reset(&chat, chat_summary("c-image-rule", ChatState::Idle)));
    harness.key("i h e l l o");

    let path = write_temp_png("rule-line");
    attach_image_path_and_wait(&mut harness, &path).await;
    std::fs::remove_file(&path).ok();

    let screen = harness.screen();
    let chip_row = screen
        .iter()
        .find(|l| l.contains("[image:"))
        .unwrap_or_else(|| panic!("the staged image must be named on screen: {screen:?}"));
    assert!(
        chip_row.contains("INSERT"),
        "the chip must share the rule line with the prompt title, taking no row of its own: {chip_row}"
    );
    assert!(
        screen.iter().any(|l| l.contains("hello")),
        "the typed text must still reach its own row: {screen:?}"
    );
}
