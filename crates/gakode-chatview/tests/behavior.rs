use gakode_chatview::ChatView;
use std::sync::OnceLock;

use gakode_contracts::testing::chat_summary;
use gakode_contracts::{
    AgentInfo, AgentMode, AttentionBody, AttentionItem, Catalog, ChatChange, ChatPush,
    ChatSnapshot, ChatState, ChatSummary, ClientRequest, ClientResponse, ClientResult, CommandInfo,
    Decision, FinishKind, LiveEvent, LogBody, LogRecord, Message, Overview, Part, Push,
    QuestionOption, Role, ServiceError, ToolCall, ToolDisplay, ToolResult, ToolStatus, Usage,
};
use gakode_core::{
    AttentionId, CallId, ChatId, InputEvent, Mods, MouseButton, MouseKind, ProjectId, TermId,
    TurnId,
};
use gakode_tui::{Action, Harness, Place};

fn empty_snapshot(summary: ChatSummary) -> ChatSnapshot {
    ChatSnapshot {
        summary,
        records: Vec::new(),
        more_before: None,
        live_text: String::new(),
        live_reasoning: String::new(),
    }
}

fn approval_item(chat: &ChatId, tool: &str) -> AttentionItem {
    AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 1,
        body: AttentionBody::Approval {
            tool: tool.into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        },
    }
}

fn tool_call_message(path: &str) -> Message {
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "read_file".into(),
        args: serde_json::json!({"path": path}),
    };
    Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall { call }],
    }
}

fn record(message: Message) -> LogRecord {
    LogRecord {
        v: 1,
        seq: 1,
        at: 1,
        body: LogBody::Message {
            turn: TurnId::new(),
            message,
        },
    }
}

/// `open()` always sends a `ChatWatch` request through `Cx::request`, visible here too; keep
/// only the `Decide` requests the test actually cares about.
fn decide_requests(requests: Vec<(u64, ClientRequest)>) -> Vec<(AttentionId, Decision)> {
    requests
        .into_iter()
        .filter_map(|(_, req)| match req {
            ClientRequest::Decide { id, decision } => Some((id, decision)),
            _ => None,
        })
        .collect()
}

fn question_item(
    chat: &ChatId,
    question: &str,
    options: Vec<QuestionOption>,
    allow_freeform: bool,
) -> AttentionItem {
    AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 1,
        body: AttentionBody::Question {
            question: question.into(),
            options,
            allow_freeform,
            multiple: false,
        },
    }
}

/// Extracts the first queued `Action::Pick`'s items, consuming `actions`.
fn pick_items(actions: Vec<Action>) -> Option<Vec<gakode_tui::PickItem>> {
    for action in actions {
        if let Action::Pick { items, .. } = action {
            return Some(items);
        }
    }
    None
}

/// Extracts the first queued `Action::Prompt`'s `run` closure, consuming `actions`.
fn prompt_run(actions: Vec<Action>) -> Option<Box<dyn FnOnce(String) -> Vec<Action> + Send>> {
    for action in actions {
        if let Action::Prompt { run, .. } = action {
            return Some(run);
        }
    }
    None
}

#[test]
fn streamed_text_is_replaced_by_the_committed_message() {
    let chat = ChatId::from("c-stream");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-stream", ChatState::Responding)),
        },
    });
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::TextDelta {
                text: "partial reply".into(),
            },
        },
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("partial reply"));

    let message = Message {
        role: Role::Assistant,
        parts: vec![Part::Text {
            text: "final reply".into(),
        }],
    };
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: record(message),
        },
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("final reply"));
    assert!(!screen.contains("partial reply"));
}

#[test]
fn tool_calls_fold_and_unfold_with_tab() {
    let chat = ChatId::from("c-fold");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-fold", ChatState::Idle));
    snapshot.records.push(record(tool_call_message("a.rs")));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("⏵"));
    assert!(!screen.contains("Arguments:"));

    harness.key("TAB");
    let screen = harness.screen().join("\n");
    assert!(screen.contains("⏷"));
    assert!(screen.contains("Arguments:"));
}

#[test]
fn prompts_have_a_header_and_long_actions_take_one_row() {
    let chat = ChatId::from("c-look");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 40, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-look", ChatState::Idle));
    snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "please look".into(),
        }],
    }));
    // shell_command's label is the full command verbatim (unlike read_file, which shortens
    // to the last path component when closed), so a long one still exercises the cut.
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "shell_command".into(),
        args: serde_json::json!({"command": "x".repeat(200)}),
    };
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall { call }],
    }));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen();
    // The user's message has no "You" header and no "> " prefix.
    assert!(!screen.iter().any(|l| l.contains("You")));
    let row = |text: &str| screen.iter().position(|l| l.contains(text)).unwrap();
    assert!(!screen[row("please look")].contains('>'));
    assert_eq!(screen.iter().filter(|l| l.contains("xxxx")).count(), 1);
    // Cut label: "…" comes before the trailing note (the pending call's mark).
    assert!(screen[row("xxxx")].contains('…'));
}

#[test]
fn gx_then_j_moves_the_cursor_down_exactly_one_line() {
    let chat = ChatId::from("c-gx");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-gx", ChatState::Idle));
    snapshot.records.push(record(tool_call_message("a.rs")));
    snapshot.records.push(record(tool_call_message("b.rs")));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    // "gx" must not leave a stray "g" pending in the (read-only) transcript buffer; if it did,
    // the following "j" would be misinterpreted as completing a "g" sequence instead of moving.
    harness.key("g x j TAB");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("⏵ Reading a.rs"));
    assert!(screen.contains("⏷ Reading b.rs"));
}

#[test]
fn bracket_navigation_jumps_between_messages() {
    let chat = ChatId::from("c-brackets");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-brackets", ChatState::Idle));
    snapshot.records.push(record(tool_call_message("a.rs")));
    snapshot.records.push(record(tool_call_message("b.rs")));
    snapshot.records.push(record(tool_call_message("c.rs")));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    harness.key("] ] ] ] [ [ TAB");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("⏵ Reading a.rs"));
    assert!(screen.contains("⏷ Reading b.rs"));
    assert!(screen.contains("⏵ Reading c.rs"));
}

#[test]
fn diff_preview_renders_in_an_approval() {
    let chat = ChatId::from("c-diff");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: Some(ToolDisplay::Diff {
                path: "a.rs".into(),
                unified: "+added\n-removed\n".into(),
            }),
            reason: None,
        },
        ..approval_item(&chat, "edit_file")
    };
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Editing file a.rs +1 -1"));
    assert!(screen.contains("+added"));
    assert!(screen.contains("-removed"));
}

#[test]
fn question_option_selection_answers_with_the_label() {
    let chat = ChatId::from("c-question");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 1,
        body: AttentionBody::Question {
            question: "Proceed?".into(),
            options: vec![
                QuestionOption {
                    label: "Yes".into(),
                    description: None,
                },
                QuestionOption {
                    label: "No".into(),
                    description: None,
                },
            ],
            allow_freeform: true,
            multiple: false,
        },
    };
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });

    harness.key("j");
    harness.key("RET");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    match &decides[0].1 {
        Decision::Answer { text } => assert_eq!(text, "No"),
        other => panic!("unexpected decision: {other:?}"),
    }
}

#[test]
fn question_freeform_answer_is_sent_verbatim() {
    let chat = ChatId::from("c-question-free");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: CallId::new(),
        at: 1,
        body: AttentionBody::Question {
            question: "Which file?".into(),
            options: vec![QuestionOption {
                label: "a.rs".into(),
                description: None,
            }],
            allow_freeform: true,
            multiple: false,
        },
    };
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });

    harness.key("/ o k RET");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    match &decides[0].1 {
        Decision::Answer { text } => assert_eq!(text, "ok"),
        other => panic!("unexpected decision: {other:?}"),
    }
}

#[test]
fn approve_all_decides_every_pending_approval() {
    let chat = ChatId::from("c-approve");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item1 = approval_item(&chat, "edit_file");
    let item2 = approval_item(&chat, "write_file");
    harness.overview(Overview {
        attention: vec![item1, item2],
        ..Default::default()
    });

    harness.key("A");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 2);
    for (_, decision) in &decides {
        assert!(
            matches!(decision, Decision::Allow),
            "unexpected decision: {decision:?}"
        );
    }
}

#[test]
fn approve_and_remember_only_decides_the_oldest_pending_item() {
    let chat = ChatId::from("c-remember-oldest");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let older = approval_item(&chat, "edit_file");
    let older_id = older.id.clone();
    let newer = AttentionItem {
        at: 2,
        ..approval_item(&chat, "write_file")
    };
    harness.overview(Overview {
        attention: vec![older, newer],
        ..Default::default()
    });

    harness.key("Y");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    assert_eq!(decides[0].0, older_id);
    assert!(matches!(decides[0].1, Decision::AllowAndRemember));
}

#[test]
fn reject_next_only_decides_the_oldest_pending_item() {
    let chat = ChatId::from("c-reject-oldest");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let older = approval_item(&chat, "edit_file");
    let older_id = older.id.clone();
    let newer = AttentionItem {
        at: 2,
        ..approval_item(&chat, "write_file")
    };
    harness.overview(Overview {
        attention: vec![older, newer],
        ..Default::default()
    });

    harness.key("n");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    assert_eq!(decides[0].0, older_id);
    assert!(matches!(decides[0].1, Decision::Deny { reason: None }));
}

#[test]
fn edits_badge_shows_when_auto_edit_is_on() {
    let chat = ChatId::from("c-edits");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = ChatSummary {
        auto_edit: true,
        ..chat_summary("c-edits", ChatState::Idle)
    };
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("EDITS"));
}

#[test]
fn control_characters_are_not_drawn_in_the_transcript() {
    let chat = ChatId::from("c-ctrl");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let message = Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "hi\u{1b}[31mthere".into(),
        }],
    };
    let mut snapshot = empty_snapshot(chat_summary("c-ctrl", ChatState::Idle));
    snapshot.records.push(record(message));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });
    let screen = harness.screen().join("\n");
    assert!(!screen.chars().any(|c| c.is_control() && c != '\n'));
}

#[test]
fn no_cell_holds_a_raw_tab_when_a_reply_a_tool_body_a_diff_and_the_draft_all_have_one() {
    let chat = ChatId::from("c-tabs");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-tabs", ChatState::Idle));
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::Text {
            text: "a reply\twith a tab".into(),
        }],
    }));
    let body_call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "shell_command".into(),
        args: serde_json::json!({"command": "echo\thi"}),
    };
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall {
            call: body_call.clone(),
        }],
    }));
    snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::ToolOutput {
            call_id: body_call.id,
            provider_id: "1".into(),
            result: ToolResult::text("out\tput\twith tabs"),
        }],
    }));
    let diff_call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "edit_file".into(),
        args: serde_json::json!({"path": "a.rs"}),
    };
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall {
            call: diff_call.clone(),
        }],
    }));
    snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::ToolOutput {
            call_id: diff_call.id,
            provider_id: "1".into(),
            result: ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Diff {
                    path: "a.rs".into(),
                    unified: "+added\twith a tab\n-removed\n".into(),
                }),
            },
        }],
    }));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });
    // Jumps from the reply to the shell_command fold, opens it, jumps to the edit_file fold
    // (also opening it), so both tool bodies (one plain, one a diff) are drawn.
    harness.key("[ [ TAB ] ] TAB");
    paste(&mut harness, "a draft\twith a tab");

    let screen = harness.screen();
    assert!(
        screen
            .iter()
            .any(|l| l.contains("reply") && l.contains("with a tab")),
        "reply not shown: {screen:?}"
    );
    assert!(
        screen
            .iter()
            .any(|l| l.contains("out") && l.contains("put")),
        "tool body not shown: {screen:?}"
    );
    assert!(
        screen
            .iter()
            .any(|l| l.contains("added") && l.contains("with a tab")),
        "diff not shown: {screen:?}"
    );
    assert!(
        screen
            .iter()
            .any(|l| l.contains("draft") && l.contains("with a tab")),
        "draft not shown: {screen:?}"
    );
    assert!(
        !screen
            .iter()
            .flat_map(|line| line.chars())
            .any(|c| c.is_control() && c != '\n'),
        "a control character reached the screen: {screen:?}"
    );
}

#[test]
fn reset_push_replaces_the_whole_transcript() {
    let chat = ChatId::from("c-reset-replace");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    let first = Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "first batch".into(),
        }],
    };
    let mut snapshot1 = empty_snapshot(chat_summary("c-reset-replace", ChatState::Idle));
    snapshot1.records.push(record(first));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: snapshot1,
        },
    });
    assert!(harness.screen().join("\n").contains("first batch"));

    let second = Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "second batch".into(),
        }],
    };
    let mut snapshot2 = empty_snapshot(chat_summary("c-reset-replace", ChatState::Idle));
    snapshot2.records.push(record(second));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: snapshot2,
        },
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("second batch"));
    assert!(!screen.contains("first batch"));
}

#[test]
fn scrolling_above_more_before_loads_older_history() {
    let chat = ChatId::from("c-history");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    let newest = Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "newest line".into(),
        }],
    };
    let mut snapshot = empty_snapshot(chat_summary("c-history", ChatState::Idle));
    snapshot.more_before = Some(100);
    snapshot.records.push(record(newest));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    // The cursor is already at line 0 (top); trying to move further up triggers the fetch.
    harness.key("k");

    let requests = harness.requests();
    let history = requests
        .iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatHistory { before: 100, .. }));
    let (tag, _) = history.expect("expected a ChatHistory request with before=100");
    let tag = *tag;

    let older = Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "older line".into(),
        }],
    };
    let mut older_record = record(older);
    older_record.seq = 0;
    older_record.at = 1;
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Records {
                records: vec![older_record],
            },
        },
    );

    let screen = harness.screen().join("\n");
    assert!(screen.contains("older line"));
    assert!(screen.contains("newest line"));
}

#[test]
fn chat_watch_failure_shows_an_error_notice_instead_of_opening_blank() {
    let chat = ChatId::from("c-watch-failure");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    let requests = harness.requests();
    let (tag, _) = requests
        .iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatWatch { .. }))
        .expect("open() must send a ChatWatch request");
    let tag = *tag;

    harness.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Failed {
                message: "record too large to deliver".into(),
            },
        },
    );

    assert!(
        harness.actions().iter().any(|a| matches!(
            a,
            Action::Notice {
                level: gakode_contracts::NoticeLevel::Error,
                ..
            }
        )),
        "a failed watch must show an error notice instead of opening blank"
    );
}

#[test]
fn failed_history_page_on_a_chat_at_line_0_retries_on_the_next_k_but_not_before() {
    let chat = ChatId::from("c-history-failure");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    // Two lines, so line 0 is not also the bottom (dropping the "You" header means a
    // genuinely single-line chat has only one row and can never be scrolled off its own
    // bottom; any later live push would then keep following the cursor there too).
    let mut snapshot = empty_snapshot(chat_summary("c-history-failure", ChatState::Idle));
    snapshot.more_before = Some(100);
    snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "first line".into(),
        }],
    }));
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::Text {
            text: "second line".into(),
        }],
    }));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    harness.key("g g");
    let (tag, _) = harness
        .requests()
        .into_iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatHistory { before: 100, .. }))
        .expect("expected a ChatHistory request with before=100");

    harness.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Failed {
                message: "could not read history".into(),
            },
        },
    );
    assert!(
        harness.actions().iter().any(|a| matches!(
            a,
            Action::Notice {
                level: gakode_contracts::NoticeLevel::Error,
                ..
            }
        )),
        "a failed history page must show an error notice instead of showing nothing"
    );

    // A redraw or an unrelated push must not repeat the request on their own.
    let _ = harness.screen();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::TextDelta { text: "x".into() },
        },
    });
    assert!(
        !harness
            .requests()
            .iter()
            .any(|(_, req)| matches!(req, ClientRequest::ChatHistory { before: 100, .. })),
        "a redraw or an unrelated push must not repeat a failed request"
    );

    // One explicit "k" makes exactly one new request for the same page.
    harness.key("k");
    let retried: Vec<_> = harness
        .requests()
        .into_iter()
        .filter(|(_, req)| matches!(req, ClientRequest::ChatHistory { before: 100, .. }))
        .collect();
    assert_eq!(
        retried.len(),
        1,
        "an explicit k on a chat that can never leave line 0 must still make exactly one \
         new request"
    );
}

#[test]
fn scrolling_above_more_before_with_content_too_tall_to_fit_keeps_the_anchor_and_clamps_the_top() {
    let chat = ChatId::from("c-history-tall");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    let mut snapshot = empty_snapshot(chat_summary("c-history-tall", ChatState::Idle));
    snapshot.more_before = Some(100);
    for i in 0..30 {
        snapshot.records.push(record(Message {
            role: Role::User,
            parts: vec![Part::Text {
                text: format!("line{i}"),
            }],
        }));
    }
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    // 30 lines do not fit this viewport; jump to the top (line0 visible, line29 is not).
    harness.key("g g");
    let screen = harness.screen().join("\n");
    assert!(screen.contains("line0"));
    assert!(!screen.contains("line29"));

    harness.key("k");
    let requests = harness.requests();
    let history = requests
        .iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatHistory { before: 100, .. }));
    let (tag, _) = history.expect("expected a ChatHistory request with before=100");
    let tag = *tag;

    let mut older_record = record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "older-anchor".into(),
        }],
    });
    older_record.seq = 0;
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Records {
                records: vec![older_record],
            },
        },
    );

    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("line0"),
        "the previously visible anchor must stay visible"
    );
    assert!(
        !screen.contains("older-anchor"),
        "the newly prepended line is scrolled just out of view, not jumped to"
    );
    assert!(
        !screen.contains("line29"),
        "the viewport must still be clamped, not showing everything at once"
    );
}

/// `send_prompt` queues a `ChatSend` through `Action::Request` (so a failure becomes a Notice),
/// not through `Cx::request`, so it shows up in `harness.actions()`, not `harness.requests()`.
fn sent_chat_input(actions: &[Action]) -> Option<Vec<Part>> {
    actions.iter().find_map(|a| match a {
        Action::Request {
            req: ClientRequest::ChatSend { input, .. },
            ..
        } => Some(input.clone()),
        _ => None,
    })
}

#[test]
fn enter_in_normal_mode_sends_the_prompt() {
    let chat = ChatId::from("c-send-normal");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.key("i h i ESC RET");

    let actions = harness.actions();
    let input = sent_chat_input(&actions).expect("expected a ChatSend request");
    assert!(matches!(&input[0], Part::Text { text } if text == "hi"));
}

#[test]
fn ctrl_enter_sends_from_insert_mode() {
    let chat = ChatId::from("c-send-insert");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.key("i h i C-RET");

    let actions = harness.actions();
    let input = sent_chat_input(&actions).expect("expected a ChatSend request");
    assert!(matches!(&input[0], Part::Text { text } if text == "hi"));
}

#[test]
fn ctrl_c_twice_stops_the_turn() {
    let chat = ChatId::from("c-stop");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.key("i C-c C-c");

    let actions = harness.actions();
    let stopped = actions.iter().any(|a| {
        matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCancel { chat: c },
                ..
            } if *c == chat
        )
    });
    assert!(stopped, "expected a ChatCancel request");
}

#[test]
fn ctrl_x_ctrl_e_opens_an_editor_and_reloads_on_close() {
    let chat = ChatId::from("c-neovim-edit");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.key("i h i C-x C-e");

    let requests = harness.requests();
    let opened = requests
        .iter()
        .find(|(_, req)| matches!(req, ClientRequest::TermOpen { .. }));
    let (tag, _) = opened.expect("expected a TermOpen request");
    let tag = *tag;

    let path = std::env::temp_dir().join(format!("gakode-prompt-{}.md", chat.as_str()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hi");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the prompt temp file must be private");
    }

    let term = TermId::new();
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Term { id: term.clone() },
        },
    );
    let did_open = harness
        .actions()
        .iter()
        .any(|a| matches!(a, Action::Open { spec, .. } if spec.kind == "term"));
    assert!(did_open, "expected the editor's terminal to be opened");

    std::fs::write(&path, "edited externally").unwrap();
    harness.push(Push::TermExited {
        term,
        code: Some(0),
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("edited externally"));
    assert!(!path.exists());
}

// --- prompt border titles by state and typed text visibility ---

#[test]
fn not_editing_shows_the_write_a_message_hint() {
    let chat = ChatId::from("c-prompt-hint");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    let screen = harness.screen().join("\n");
    assert!(screen.contains("i: write a message"));
}

#[test]
fn a_freeform_question_shows_the_answer_hint_instead() {
    let chat = ChatId::from("c-prompt-freeform");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "what now?", Vec::new(), true)],
        ..Default::default()
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("answer the question above"));
}

#[test]
fn a_question_with_options_and_freeform_shows_the_answer_hint_before_i_is_pressed() {
    let chat = ChatId::from("c-prompt-options-freeform");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let options = vec![QuestionOption {
        label: "Yes".into(),
        description: None,
    }];
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Proceed?", options, true)],
        ..Default::default()
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("answer the question above"));
    assert!(!screen.contains("i: write a message"));
}

#[test]
fn a_question_with_options_and_no_freeform_keeps_the_write_a_message_hint() {
    let chat = ChatId::from("c-prompt-options-no-freeform");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let options = vec![QuestionOption {
        label: "Yes".into(),
        description: None,
    }];
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Proceed?", options, false)],
        ..Default::default()
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("i: write a message"));
    assert!(!screen.contains("answer the question above"));
}

#[test]
fn the_answer_hint_does_not_stick_after_the_question_disappears_unanswered() {
    let chat = ChatId::from("c-prompt-question-gone");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "what now?", Vec::new(), true)],
        ..Default::default()
    });
    assert!(
        harness
            .screen()
            .join("\n")
            .contains("answer the question above")
    );

    harness.overview(Overview::default());

    let screen = harness.screen().join("\n");
    assert!(screen.contains("i: write a message"));
    assert!(!screen.contains("answer the question above"));
}

#[test]
fn pressing_i_shows_the_insert_hint() {
    let chat = ChatId::from("c-prompt-insert");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    harness.key("i");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("INSERT"));
    assert!(screen.contains("ESC RET: send"));
    assert!(screen.contains("C-RET: send"));
}

#[test]
fn leaving_insert_mode_shows_the_normal_hint() {
    let chat = ChatId::from("c-prompt-normal");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    harness.key("i ESC");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("NORMAL"));
    assert!(screen.contains("RET: send"));
    assert!(screen.contains("i: insert"));
    assert!(screen.contains("ESC: transcript"));
}

#[test]
fn visual_mode_in_the_prompt_shows_the_back_to_normal_hint() {
    let chat = ChatId::from("c-prompt-visual");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    harness.key("i ESC v");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("ESC: back to normal mode"));
}

#[test]
fn typed_text_is_visible_after_entering_insert_mode() {
    let chat = ChatId::from("c-prompt-typed");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);

    harness.key("i h e l l o");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("hello"));
}

// --- 1. commands that could not be tested before Harness::command()/message() existed ---

#[test]
fn toggle_auto_edit_command_in_a_jailed_project_applies_at_once() {
    let chat = ChatId::from("c-auto-edit-jailed");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = chat_summary("c-auto-edit-jailed", ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    harness.overview(Overview {
        projects: vec![gakode_contracts::ProjectSummary {
            id: project.clone(),
            ..gakode_contracts::testing::project_summary(
                project.as_str(),
                gakode_contracts::ProjectState::Ready,
            )
        }],
        ..Default::default()
    });

    harness.command("chat.toggle-auto-edit");

    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::Request {
            req: ClientRequest::ChatUpdate {
                change: ChatChange::AutoEdit { on: true },
                ..
            },
            ..
        }
    )));
}

#[test]
fn toggle_auto_edit_command_in_an_unjailed_project_asks_first() {
    let chat = ChatId::from("c-auto-edit-unjailed");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = chat_summary("c-auto-edit-unjailed", ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    let unjailed = gakode_contracts::ProjectSummary {
        id: project.clone(),
        jailed: false,
        ..gakode_contracts::testing::project_summary(
            project.as_str(),
            gakode_contracts::ProjectState::Ready,
        )
    };
    harness.overview(Overview {
        projects: vec![unjailed],
        ..Default::default()
    });

    harness.command("chat.toggle-auto-edit");

    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(a, Action::Confirm { .. })));
    assert!(!actions.iter().any(|a| matches!(a, Action::Request { .. })));
}

#[test]
fn approve_all_command_decides_every_pending_approval() {
    let chat = ChatId::from("c-approve-all-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![
            approval_item(&chat, "edit_file"),
            approval_item(&chat, "write_file"),
        ],
        ..Default::default()
    });

    harness.command("chat.approve-all");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 2);
}

#[test]
fn approve_and_remember_command_decides_only_the_oldest() {
    let chat = ChatId::from("c-remember-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let older = approval_item(&chat, "edit_file");
    let older_id = older.id.clone();
    let newer = AttentionItem {
        at: 2,
        ..approval_item(&chat, "write_file")
    };
    harness.overview(Overview {
        attention: vec![older, newer],
        ..Default::default()
    });

    harness.command("chat.approve-and-remember");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    assert_eq!(decides[0].0, older_id);
    assert!(matches!(decides[0].1, Decision::AllowAndRemember));
}

#[test]
fn reject_next_command_decides_only_the_oldest() {
    let chat = ChatId::from("c-reject-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let older = approval_item(&chat, "edit_file");
    let older_id = older.id.clone();
    let newer = AttentionItem {
        at: 2,
        ..approval_item(&chat, "write_file")
    };
    harness.overview(Overview {
        attention: vec![older, newer],
        ..Default::default()
    });

    harness.command("chat.reject-next");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    assert_eq!(decides[0].0, older_id);
    assert!(matches!(decides[0].1, Decision::Deny { reason: None }));
}

#[test]
fn delete_command_confirms_without_creating_a_new_chat() {
    let chat = ChatId::from("c-delete-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.command("chat.delete");

    let mut actions = harness.actions().into_iter();
    let Some(Action::Confirm { yes, .. }) = actions.next() else {
        panic!("expected a confirm action")
    };
    assert!(!yes.iter().any(|a| matches!(
        a,
        Action::Request {
            req: ClientRequest::ChatCreate { .. },
            ..
        }
    )));
}

#[test]
fn delete_and_new_command_confirms_with_a_new_chat_in_the_same_project() {
    let chat = ChatId::from("c-delete-new-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = chat_summary("c-delete-new-cmd", ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });

    harness.command("chat.delete-and-new");

    let mut actions = harness.actions().into_iter();
    let Some(Action::Confirm { yes, .. }) = actions.next() else {
        panic!("expected a confirm action")
    };
    assert!(yes.iter().any(|a| matches!(
        a,
        Action::Request { req: ClientRequest::ChatCreate { new }, .. } if new.project == project
    )));
}

#[test]
fn profile_command_offers_a_new_chat_on_engine_change() {
    let chat = ChatId::from("c-profile-engine-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = chat_summary("c-profile-engine-cmd", ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    harness.catalog(Catalog {
        profiles: vec!["private".into()],
        ..Default::default()
    });

    harness.command("chat.profile");
    let items = pick_items(harness.actions()).expect("expected a Pick action");
    assert_eq!(items.len(), 1);
    let Action::Message { value } = &items[0].actions[0] else {
        panic!("expected a message action")
    };
    harness.message(value.clone());

    let requests = harness.requests();
    let (tag, _) = requests
        .iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatUpdate { .. }))
        .expect("expected a ChatUpdate request");
    let tag = *tag;
    harness.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::EngineChange,
        },
    );

    let actions = harness.actions();
    let offered = actions.iter().any(|a| {
        matches!(a, Action::Confirm { yes, .. } if yes.iter().any(|y| matches!(
            y,
            Action::Request { req: ClientRequest::ChatCreate { new }, .. }
                if new.project == project && new.profile.as_deref() == Some("private")
        )))
    });
    assert!(
        offered,
        "expected an offer to start a new chat on engine change"
    );
}

#[test]
fn agent_command_lists_only_primary_agents() {
    let chat = ChatId::from("c-agent-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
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
                description: "".into(),
            },
        ],
        ..Default::default()
    });

    harness.command("chat.agent");

    let items = pick_items(harness.actions()).expect("expected a Pick action");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].label, "lead");
    let Action::Request {
        req: ClientRequest::ChatUpdate { change, .. },
        ..
    } = &items[0].actions[0]
    else {
        panic!("expected a ChatUpdate request")
    };
    assert!(matches!(change, ChatChange::Agent { agent } if agent == "lead"));
}

#[test]
fn next_agent_command_cycles_to_the_following_primary_agent() {
    let chat = ChatId::from("c-next-agent-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = ChatSummary {
        agent: "lead".into(),
        ..chat_summary("c-next-agent-cmd", ChatState::Idle)
    };
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    harness.catalog(Catalog {
        agents: vec![
            AgentInfo {
                name: "lead".into(),
                mode: AgentMode::Primary,
                description: "".into(),
            },
            AgentInfo {
                name: "solo".into(),
                mode: AgentMode::Primary,
                description: "".into(),
            },
        ],
        ..Default::default()
    });

    harness.command("chat.next-agent");

    let actions = harness.actions();
    let next = actions.iter().find_map(|a| match a {
        Action::Request {
            req:
                ClientRequest::ChatUpdate {
                    change: ChatChange::Agent { agent },
                    ..
                },
            ..
        } => Some(agent.clone()),
        _ => None,
    });
    assert_eq!(next.as_deref(), Some("solo"));
}

#[test]
fn rename_command_updates_the_title_once_typed() {
    let chat = ChatId::from("c-rename-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.command("chat.rename");
    let run = prompt_run(harness.actions()).expect("expected a prompt action");
    let followups = run("New title".to_string());

    assert!(followups.iter().any(|a| matches!(
        a,
        Action::Request {
            req: ClientRequest::ChatUpdate {
                change: ChatChange::Title { title },
                ..
            },
            ..
        } if title == "New title"
    )));
}

#[test]
fn compact_command_sends_a_chat_compact_request() {
    let chat = ChatId::from("c-compact-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.command("chat.compact");

    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::Request { req: ClientRequest::ChatCompact { chat: c }, .. } if *c == chat
    )));
}

#[test]
fn add_file_command_reads_through_the_worker_not_the_filesystem() {
    let chat = ChatId::from("c-add-file-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = chat_summary("c-add-file-cmd", ChatState::Idle);
    let project = summary.project.clone();
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });

    harness.command("chat.add-file");
    let run = prompt_run(harness.actions()).expect("expected a prompt action");
    let followups = run("src/a.rs".to_string());
    let mut value = None;
    for action in followups {
        if let Action::Message { value: v } = action {
            value = Some(v);
            break;
        }
    }
    harness.message(value.expect("expected a message action"));

    let requests = harness.requests();
    let (tag, _) = requests
        .iter()
        .find(|(_, req)| {
            matches!(
                req,
                ClientRequest::ProjectTool { tool, project: p, .. }
                    if tool == "gakode__read_file" && *p == project
            )
        })
        .expect("expected a ProjectTool read_file request");
    let tag = *tag;

    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Tool {
                result: ToolResult::text("fn main() {}"),
            },
        },
    );

    let screen = harness.screen().join("\n");
    assert!(screen.contains("src/a.rs"));
    assert!(screen.contains("fn main"));
}

#[test]
fn stop_command_sends_a_chat_cancel_request() {
    let chat = ChatId::from("c-stop-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.command("chat.stop");

    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::Request { req: ClientRequest::ChatCancel { chat: c }, .. } if *c == chat
    )));
}

// --- 2/3. area message (width/page size) and scroll-follow ---

#[test]
fn scrolling_keeps_the_cursor_visible_and_hides_lines_above_it() {
    let chat = ChatId::from("c-scroll");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 10);
    let mut snapshot = empty_snapshot(chat_summary("c-scroll", ChatState::Idle));
    for i in 0..10 {
        snapshot
            .records
            .push(record(tool_call_message(&format!("file{i}.rs"))));
    }
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("file0.rs"),
        "the earliest call should be scrolled out of view"
    );
    assert!(
        screen.contains("file9.rs"),
        "the latest call should be visible"
    );
}

#[test]
fn transcript_follows_new_content_when_already_at_the_end() {
    let chat = ChatId::from("c-follow-end");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-follow-end", ChatState::Idle));
    snapshot.records.push(record(tool_call_message("a.rs")));
    snapshot.records.push(record(tool_call_message("b.rs")));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    // Right after Reset the cursor already follows to the bottom (the last message).

    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: record(tool_call_message("c.rs")),
        },
    });
    harness.key("TAB");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("⏵ Reading a.rs"));
    assert!(screen.contains("⏵ Reading b.rs"));
    assert!(screen.contains("⏷ Reading c.rs"));
}

#[test]
fn transcript_does_not_jump_when_scrolled_away_from_the_end() {
    let chat = ChatId::from("c-stay-put");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-stay-put", ChatState::Idle));
    snapshot.records.push(record(tool_call_message("a.rs")));
    snapshot.records.push(record(tool_call_message("b.rs")));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    harness.key("g g");
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: record(tool_call_message("c.rs")),
        },
    });
    harness.key("TAB");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("⏷ Reading a.rs"));
    assert!(screen.contains("⏵ Reading b.rs"));
    assert!(screen.contains("⏵ Reading c.rs"));
}

// --- 5. remaining gaps ---

#[test]
fn long_lines_wrap_across_screen_rows() {
    let chat = ChatId::from("c-wrap");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 20, 24);
    let long_text = "word ".repeat(10);
    let message = Message {
        role: Role::User,
        parts: vec![Part::Text { text: long_text }],
    };
    let mut snapshot = empty_snapshot(chat_summary("c-wrap", ChatState::Idle));
    snapshot.records.push(record(message));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen();
    let rows_with_word = screen.iter().filter(|l| l.contains("word")).count();
    assert!(
        rows_with_word > 1,
        "expected the long line to wrap across multiple rows, got: {screen:?}"
    );
}

#[test]
fn wide_characters_render_without_losing_content() {
    let chat = ChatId::from("c-wide");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let message = Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "你好世界".into(),
        }],
    };
    let mut snapshot = empty_snapshot(chat_summary("c-wide", ChatState::Idle));
    snapshot.records.push(record(message));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    // ratatui marks the trailing cell of each double-width glyph with a padding space, so
    // strip whitespace before checking the characters survived in order.
    let screen: String = harness
        .screen()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(screen.contains("你好世界"));
}

#[test]
fn running_tools_and_progress_are_visible_until_the_result_arrives() {
    let chat = ChatId::from("c-running");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-running", ChatState::Tool)),
        },
    });
    let call = CallId::new();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolRunning {
                call: call.clone(),
                name: "shell_command".into(),
                detail: "npm test".into(),
            },
        },
    });
    // The running label carries the formatted command, not the raw tool name.
    let screen = harness.screen().join("\n");
    assert!(screen.contains("npm test"));

    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolProgress {
                call: call.clone(),
                text: "50%".into(),
            },
        },
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("50%"));

    let output = Message {
        role: Role::User,
        parts: vec![Part::ToolOutput {
            call_id: call,
            provider_id: "1".into(),
            result: ToolResult::text("done"),
        }],
    };
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: record(output),
        },
    });
    let screen = harness.screen().join("\n");
    assert!(!screen.contains("50%"));
}

#[test]
fn live_reasoning_is_shown_while_streaming_after_tab() {
    let chat = ChatId::from("c-reasoning");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-reasoning", ChatState::Thinking)),
        },
    });
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Live {
            event: LiveEvent::ReasoningDelta {
                text: "thinking about it".into(),
            },
        },
    });
    // While it streams the fold is closed ("Thinking..."); its text only shows once opened.
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Thinking..."));
    assert!(!screen.contains("thinking about it"));

    harness.key("TAB");
    let screen = harness.screen().join("\n");
    assert!(screen.contains("thinking about it"));
}

#[test]
fn progress_shows_rate_limited_and_the_header_drops_tokens_context_and_cost() {
    let chat = ChatId::from("c-header");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut summary = chat_summary("c-header", ChatState::RateLimited { until: Some(123) });
    summary.queued = 2;
    summary.usage = Usage {
        input: 100,
        output: 50,
        cache_read: 0,
        cache_write: 0,
    };
    summary.context_percent = Some(42);
    summary.cost_usd = Some(0.5);
    summary.cost_estimated = true;
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });

    // The rate-limited text is now the progress line, not the header; tokens, context and
    // cost left the header for the bottom bar.
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Rate limited until 123"));
    assert!(!screen.contains("queued 2"));
    assert!(!screen.contains("150tok"));
    assert!(!screen.contains("ctx42%"));
    assert!(!screen.contains("~$0.5000"));
}

#[test]
fn a_failed_turn_shows_its_error_in_the_transcript() {
    let chat = ChatId::from("c-failed");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let summary = ChatSummary {
        state: ChatState::Failed {
            message: "boom".into(),
        },
        ..chat_summary("c-failed", ChatState::Idle)
    };
    let mut snapshot = empty_snapshot(summary);
    snapshot.records.push(LogRecord {
        v: 1,
        seq: 1,
        at: 1,
        body: LogBody::TurnFinished {
            turn: TurnId::new(),
            outcome: FinishKind::Failed,
            error: Some("boom".into()),
        },
    });
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("Turn failed: boom"));
}

#[test]
fn an_interrupted_turn_without_an_error_still_shows_a_notice() {
    let chat = ChatId::from("c-interrupted");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-interrupted", ChatState::Interrupted));
    snapshot.records.push(LogRecord {
        v: 1,
        seq: 1,
        at: 1,
        body: LogBody::TurnFinished {
            turn: TurnId::new(),
            outcome: FinishKind::Interrupted,
            error: None,
        },
    });
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("Turn interrupted"));
}

#[test]
fn notices_are_shown_in_the_transcript() {
    let chat = ChatId::from("c-notice");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-notice", ChatState::Idle));
    snapshot.records.push(LogRecord {
        v: 1,
        seq: 1,
        at: 1,
        body: LogBody::Notice {
            text: "hook ran".into(),
        },
    });
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });
    assert!(harness.screen().join("\n").contains("hook ran"));
}

#[test]
fn a_question_without_options_starts_in_freeform_directly() {
    let chat = ChatId::from("c-no-options");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = question_item(&chat, "What should it be called?", Vec::new(), true);
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });

    harness.key("h i RET");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    match &decides[0].1 {
        Decision::Answer { text } => assert_eq!(text, "hi"),
        other => panic!("unexpected decision: {other:?}"),
    }
}

#[test]
fn several_pending_approvals_show_a_count() {
    let chat = ChatId::from("c-several");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![
            approval_item(&chat, "edit_file"),
            approval_item(&chat, "write_file"),
            approval_item(&chat, "shell_command"),
        ],
        ..Default::default()
    });

    let screen = harness.screen().join("\n");
    assert!(screen.contains("1 of 3 pending"));
}

#[test]
fn ret_toggles_blocks_and_opens_sub_agents() {
    let chat = ChatId::from("c-ret-fold");
    let sub_chat = ChatId::from("c-ret-fold-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let spawn = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "spawn_agent".into(),
        args: serde_json::json!({}),
    };
    let spawn_id = spawn.id.clone();
    let mut snapshot = empty_snapshot(chat_summary("c-ret-fold", ChatState::Idle));
    snapshot.records.push(record(tool_call_message("a.rs")));
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall { call: spawn }],
    }));
    snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::ToolOutput {
            call_id: spawn_id,
            provider_id: "1".into(),
            result: ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent {
                    chat: sub_chat.clone(),
                }),
            },
        }],
    }));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    // RET on the first (non-agent) fold toggles it open, then closed again.
    harness.key("g g");
    let screen = harness.screen().join("\n");
    assert!(!screen.contains("Arguments:"));
    harness.key("RET");
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Arguments:"), "RET must fold a block open");
    harness.key("RET");
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains("Arguments:"),
        "RET must fold it back closed"
    );

    // RET on the sub-agent's line opens its chat instead of folding it.
    harness.key("j RET");
    let opened = harness.actions().iter().any(|a| {
        matches!(a, Action::Open { spec, place: Place::Split }
            if spec.kind == "chat"
                && spec.arg.get("chat").and_then(|v| v.as_str()) == Some(sub_chat.as_str()))
    });
    assert!(opened, "RET on a sub-agent line must open its chat");
}

#[test]
fn pressing_enter_on_a_sub_agent_tool_call_opens_its_chat() {
    let chat = ChatId::from("c-subagent-open");
    let sub_chat = ChatId::from("c-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "spawn_agent".into(),
        args: serde_json::json!({}),
    };
    let call_id = call.id.clone();
    let assistant = Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall { call }],
    };
    let output = Message {
        role: Role::User,
        parts: vec![Part::ToolOutput {
            call_id,
            provider_id: "1".into(),
            result: ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent {
                    chat: sub_chat.clone(),
                }),
            },
        }],
    };
    let mut snapshot = empty_snapshot(chat_summary("c-subagent-open", ChatState::Idle));
    snapshot.records.push(record(assistant));
    snapshot.records.push(record(output));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    harness.key("RET");

    let actions = harness.actions();
    let opened = actions.iter().any(|a| {
        matches!(a, Action::Open { spec, place: Place::Split }
            if spec.kind == "chat"
                && spec.arg.get("chat").and_then(|v| v.as_str()) == Some(sub_chat.as_str()))
    });
    assert!(opened, "expected the sub-agent's chat to be opened");
}

#[test]
fn agent_started_after_reset_primes_an_already_committed_line_for_ret_and_tab() {
    let chat = ChatId::from("c-agent-started");
    let sub_chat = ChatId::from("c-agent-started-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "spawn_agent".into(),
        args: serde_json::json!({}),
    };
    let call_id = call.id.clone();
    // Only the call itself is committed (via Reset, same as a fresh turn mid-conversation
    // would commit it): no `ToolOutput` yet, so `agent_chat` can only come from the live
    // `AgentStarted` mapping below, never from the call's own result.
    let mut snapshot = empty_snapshot(chat_summary("c-agent-started", ChatState::Tool));
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall { call }],
    }));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    // TAB opens the fold while the call is still running, with no mapping known yet: there
    // is nothing for sync_agents to watch.
    harness.key("g g");
    harness.key("TAB");
    harness.requests();

    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::AgentStarted {
                call: call_id,
                chat: sub_chat.clone(),
            },
        },
    });
    let watched = harness
        .requests()
        .iter()
        .any(|(_, req)| matches!(req, ClientRequest::ChatWatch { chat } if chat == &sub_chat));
    assert!(
        watched,
        "the already-open fold must be primed and watched as soon as its mapping arrives"
    );

    // RET on the (still open) sub-agent line now opens its chat instead of folding it;
    // opening the fold followed the cursor to its new bottom, so return to its own label
    // line first.
    harness.key("g g");
    harness.key("RET");
    let opened = harness.actions().iter().any(|a| {
        matches!(a, Action::Open { spec, place: Place::Split }
            if spec.kind == "chat"
                && spec.arg.get("chat").and_then(|v| v.as_str()) == Some(sub_chat.as_str()))
    });
    assert!(
        opened,
        "RET must open the now-primed sub-agent's chat, not fold it"
    );
}

#[test]
fn ret_opens_a_closed_agent_line_once_agent_started_arrives_with_no_reopen() {
    let chat = ChatId::from("c-agent-started-closed");
    let sub_chat = ChatId::from("c-agent-started-closed-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = ToolCall {
        id: CallId::new(),
        provider_id: "1".into(),
        name: "spawn_agent".into(),
        args: serde_json::json!({}),
    };
    let call_id = call.id.clone();
    let mut snapshot = empty_snapshot(chat_summary("c-agent-started-closed", ChatState::Tool));
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall { call }],
    }));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    // The fold is never opened: agent_chat can only be patched in place, not picked up by
    // a rebuild of its (never-built) body.
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::AgentStarted {
                call: call_id,
                chat: sub_chat.clone(),
            },
        },
    });

    harness.key("RET");
    let opened = harness.actions().iter().any(|a| {
        matches!(a, Action::Open { spec, place: Place::Split }
            if spec.kind == "chat"
                && spec.arg.get("chat").and_then(|v| v.as_str()) == Some(sub_chat.as_str()))
    });
    assert!(
        opened,
        "RET on a closed, already-committed agent line must open its chat once primed"
    );
}

#[test]
fn typed_prompt_survives_an_incoming_approval() {
    let chat = ChatId::from("c-survive");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    harness.key("i h i");
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "edit_file")],
        ..Default::default()
    });
    harness.key("!");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("hi!"));
}

#[test]
fn tab_completes_a_slash_command_from_the_catalog() {
    let chat = ChatId::from("c-slash");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.catalog(Catalog {
        commands: vec![
            CommandInfo {
                name: "help".into(),
                description: "Show help".into(),
            },
            CommandInfo {
                name: "hello".into(),
                description: "Say hello".into(),
            },
        ],
        ..Default::default()
    });

    harness.key("i / h");
    harness.key("TAB");

    // Two catalog commands match "/h", so TAB opens an in-view list instead of inserting
    // directly; it floats above the prompt, not as a separate Pick action.
    let screen = harness.screen().join("\n");
    assert!(screen.contains("/help"), "got: {screen}");
    assert!(screen.contains("Show help"), "got: {screen}");
    assert!(screen.contains("/hello"), "got: {screen}");
    assert!(screen.contains("Say hello"), "got: {screen}");

    harness.key("RET");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("/help "), "got: {screen}");
    assert!(!screen.contains("Show help"), "the list should be closed");
}

#[test]
fn an_approval_for_a_sub_agent_chat_is_shown_and_decided_from_the_root_chat() {
    let root = ChatId::from("c-root");
    let sub = ChatId::from("c-sub-approval");
    let mut harness = Harness::new(Box::new(ChatView::new(root.clone())), 80, 24);
    let item = AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: sub,
        root_chat: root,
        agent: "lead".into(),
        call: CallId::new(),
        at: 1,
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        },
    };
    let item_id = item.id.clone();
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Editing file"));

    harness.key("A");
    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    assert_eq!(decides[0].0, item_id);
}

#[test]
fn stale_history_tag_is_ignored_after_a_reset() {
    let chat = ChatId::from("c-stale-history-tag");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    let mut snapshot = empty_snapshot(chat_summary("c-stale-history-tag", ChatState::Idle));
    snapshot.more_before = Some(100);
    snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "newest".into(),
        }],
    }));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    harness.key("k");
    let requests = harness.requests();
    let (tag, _) = requests
        .iter()
        .find(|(_, req)| matches!(req, ClientRequest::ChatHistory { before: 100, .. }))
        .expect("expected a ChatHistory request");
    let tag = *tag;

    // A reset (e.g. the chat moved on) arrives before the history response does.
    let mut reset_snapshot = empty_snapshot(chat_summary("c-stale-history-tag", ChatState::Idle));
    reset_snapshot.records.push(record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "after reset".into(),
        }],
    }));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: reset_snapshot,
        },
    });

    let mut stale = record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "stale older line".into(),
        }],
    });
    stale.seq = 1;
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Records {
                records: vec![stale],
            },
        },
    );

    let screen = harness.screen().join("\n");
    assert!(screen.contains("after reset"));
    assert!(!screen.contains("stale older line"));
}

#[test]
fn history_walk_across_three_pages_keeps_the_visible_anchor_and_loses_nothing() {
    let chat = ChatId::from("c-three-page-walk");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);

    let mut snapshot = empty_snapshot(chat_summary("c-three-page-walk", ChatState::Idle));
    snapshot.more_before = Some(30);
    let mut page0 = record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "page0".into(),
        }],
    });
    page0.seq = 30;
    page0.at = 999;
    snapshot.records.push(page0);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });

    // Page 1: before=30 (a seq), the returned record's `at` is unrelated to its `seq`.
    harness.key("k");
    let requests = requests_with_before(&mut harness, 30);
    let tag1 = requests[0].0;
    let mut page1 = record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "page1".into(),
        }],
    });
    page1.seq = 20;
    page1.at = 111;
    harness.respond(
        tag1,
        ClientResult::Ok {
            value: ClientResponse::Records {
                records: vec![page1],
            },
        },
    );
    // The anchor is preserved: page0 (previously the only visible line) stays visible, and
    // since both lines together still fit the viewport, the newly prepended page1 is too.
    assert!(harness.screen().join("\n").contains("page0"));
    assert!(harness.screen().join("\n").contains("page1"));

    // A concurrent live push arrives between pages.
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Record {
            record: {
                let mut r = record(Message {
                    role: Role::User,
                    parts: vec![Part::Text {
                        text: "live-between".into(),
                    }],
                });
                r.seq = 31;
                r
            },
        },
    });

    // The live push just followed to the bottom; "gg" reliably returns to the top
    // regardless of exactly how far down that moved the cursor.
    harness.key("g g");
    let requests2 = requests_with_before(&mut harness, 20);
    let tag2 = requests2[0].0;
    let mut page2 = record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "page2".into(),
        }],
    });
    page2.seq = 10;
    page2.at = 222;
    harness.respond(
        tag2,
        ClientResult::Ok {
            value: ClientResponse::Records {
                records: vec![page2],
            },
        },
    );

    harness.key("g g");
    let requests3 = requests_with_before(&mut harness, 10);
    let tag3 = requests3[0].0;
    let mut page3 = record(Message {
        role: Role::User,
        parts: vec![Part::Text {
            text: "page3".into(),
        }],
    });
    page3.seq = 1;
    page3.at = 333;
    harness.respond(
        tag3,
        ClientResult::Ok {
            value: ClientResponse::Records {
                records: vec![page3],
            },
        },
    );

    // Scroll all the way up: every page's content is present exactly once.
    harness.key("g g");
    let screen = harness.screen().join("\n");
    for expect in ["page0", "page1", "page2", "page3", "live-between"] {
        assert!(screen.contains(expect), "missing {expect} in:\n{screen}");
        assert_eq!(
            screen.matches(expect).count(),
            1,
            "{expect} must appear exactly once in:\n{screen}"
        );
    }
}

/// Finds every pending `ChatHistory` request with the given `before` (a seq), draining
/// `harness.requests()` in the process.
fn requests_with_before(harness: &mut Harness, before: u64) -> Vec<(u64, ClientRequest)> {
    harness
        .requests()
        .into_iter()
        .filter(
            |(_, req)| matches!(req, ClientRequest::ChatHistory { before: b, .. } if *b == before),
        )
        .collect()
}

#[tokio::test]
async fn enter_on_an_image_row_enlarges_and_q_restores() {
    let chat = ChatId::from("c-enlarge-overlay");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-enlarge-overlay", ChatState::Idle));
    snapshot.records.push(record(Message {
        role: Role::Assistant,
        parts: vec![Part::Image {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        }],
    }));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let before = harness.screen().join("\n");
    assert!(!before.contains("q/Esc to return"));

    harness.key("RET");
    let enlarged = harness.screen().join("\n");
    assert!(
        enlarged.contains("q/Esc to return"),
        "RET on an image row must show the enlarged overlay, got:\n{enlarged}"
    );

    harness.key("q");
    let restored = harness.screen().join("\n");
    assert!(
        !restored.contains("q/Esc to return"),
        "q must restore the normal chat view, got:\n{restored}"
    );
}

/// The smallest valid PNG (1x1, 8-bit grayscale): a real, decodable image so these tests
/// exercise the actual `attachment::prepare` pipeline unchanged, whether or not a packaged
/// decoder is present in this build.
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
        "gakode-chatview-behavior-{label}-{}-{nanos}.png",
        std::process::id()
    ));
    std::fs::write(&path, MINIMAL_PNG).expect("write a real temp PNG fixture");
    path
}

/// Serializes every test that dispatches a real compose job through this helper, so they
/// never contend with each other for the chatview-side process-wide job semaphore (held for
/// the whole dispatch-and-wait below, released only once this call returns).
fn image_job_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Starts `chat.attach-image` with `path` through the real `Action::Prompt` -> `run` ->
/// `Action::Message` routing (same path the real app uses once a prompt closes), then waits,
/// with a generous deadline rather than a fixed poll count, until the compose job (a real
/// `attachment::prepare` call, which may itself queue behind the shared semaphore and run a
/// multi-second subprocess) resolves one way or the other.
async fn attach_image_path_and_wait(harness: &mut Harness, path: &std::path::Path) {
    let _lock = image_job_test_lock().lock().await;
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

fn find_chat_send_tag(harness: &mut Harness) -> u64 {
    harness
        .requests()
        .into_iter()
        .find_map(|(tag, req)| matches!(req, ClientRequest::ChatSend { .. }).then_some(tag))
        .expect("expected a ChatSend request")
}

#[tokio::test]
async fn cannot_submit_while_an_image_is_still_loading() {
    let chat = ChatId::from("c-loading-blocks-send");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    harness.command("chat.attach-image");
    let run = prompt_run(harness.actions()).expect("expected a prompt action");
    let path = write_temp_png("loading-blocks-send");
    let followups = run(path.to_str().unwrap().to_string());
    let mut value = None;
    for action in followups {
        if let Action::Message { value: v } = action {
            value = Some(v);
            break;
        }
    }
    harness.message(value.expect("expected a message action"));
    // The compose job was just spawned (still Loading): sending immediately must be refused,
    // whether or not it has resolved yet.
    harness.key("i h i ESC RET");
    let requests = harness.requests();
    assert!(
        !requests
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::ChatSend { .. })),
        "must not submit while the image is still loading"
    );
    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn attaching_a_real_path_resolves_and_sends_image_then_text_exactly_once() {
    let chat = ChatId::from("c-attach-and-send");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    let path = write_temp_png("attach-and-send");

    attach_image_path_and_wait(&mut harness, &path).await;
    std::fs::remove_file(&path).ok();

    harness.key("i c a p t i o n ESC RET");

    let requests = harness.requests();
    let send_requests: Vec<&(u64, ClientRequest)> = requests
        .iter()
        .filter(|(_, r)| matches!(r, ClientRequest::ChatSend { .. }))
        .collect();
    assert_eq!(
        send_requests.len(),
        1,
        "exactly one ChatSend must be queued, got {send_requests:?}"
    );
    let ClientRequest::ChatSend { input, .. } = &send_requests[0].1 else {
        unreachable!()
    };
    assert_eq!(input.len(), 2);
    assert!(
        matches!(&input[0], Part::Image { .. }),
        "the image must come before the text"
    );
    assert!(matches!(&input[1], Part::Text { text } if text == "caption"));
}

#[tokio::test]
async fn failed_image_send_preserves_draft_and_image_then_retries_successfully() {
    let chat = ChatId::from("c-failed-image-send");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    let path = write_temp_png("failed-image-send");
    attach_image_path_and_wait(&mut harness, &path).await;
    std::fs::remove_file(&path).ok();

    harness.key("i h i ESC RET");
    let tag = find_chat_send_tag(&mut harness);

    harness.respond(
        tag,
        ClientResult::Err {
            error: ServiceError::Invalid {
                message: "boom".into(),
            },
        },
    );

    let actions = harness.actions();
    assert!(
        actions.iter().any(|a| matches!(
            a,
            Action::Notice {
                level: gakode_contracts::NoticeLevel::Error,
                ..
            }
        )),
        "the provider error must still be visible"
    );
    let screen = harness.screen().join("\n");
    assert!(screen.contains("hi"), "the draft survives a failed send");
    assert!(
        screen.contains("[image:"),
        "the staged image survives a failed send"
    );

    // Retry without spinning: the same staged image can be sent again.
    harness.key("C-RET");
    let requests = harness.requests();
    assert!(
        requests
            .iter()
            .any(|(_, r)| matches!(r, ClientRequest::ChatSend { .. })),
        "a retry after a failure must be able to send again"
    );
}

#[tokio::test]
async fn concurrent_edits_during_an_image_send_are_never_erased() {
    let chat = ChatId::from("c-concurrent-edits");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    let path = write_temp_png("concurrent-edits");
    attach_image_path_and_wait(&mut harness, &path).await;
    std::fs::remove_file(&path).ok();

    harness.key("i h i ESC RET");
    let tag = find_chat_send_tag(&mut harness);

    // The user keeps typing while the request is in flight.
    harness.key("i z z z");

    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );

    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("zzz"),
        "text typed while the send was in flight must not be erased, got:\n{screen}"
    );
    assert!(!screen.contains("[image:"), "the accepted image is cleared");
}

#[tokio::test]
async fn successful_image_send_with_no_further_edits_clears_the_draft() {
    let chat = ChatId::from("c-send-clears-draft");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    let path = write_temp_png("send-clears-draft");
    attach_image_path_and_wait(&mut harness, &path).await;
    std::fs::remove_file(&path).ok();

    harness.key("i h i ESC RET");
    let tag = find_chat_send_tag(&mut harness);
    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );

    let screen = harness.screen().join("\n");
    assert!(!screen.contains("[image:"));
    assert!(!screen.contains("hi"));
}

#[tokio::test]
async fn accepted_send_does_not_clear_a_different_image_attached_meanwhile() {
    let chat = ChatId::from("c-send-stale-image-id");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    let path1 = write_temp_png("stale-image-id-1");
    attach_image_path_and_wait(&mut harness, &path1).await;
    std::fs::remove_file(&path1).ok();

    harness.key("i c a p t i o n ESC RET");
    let tag = find_chat_send_tag(&mut harness);

    harness.command("chat.remove-image");
    let path2 = write_temp_png("stale-image-id-2");
    attach_image_path_and_wait(&mut harness, &path2).await;
    std::fs::remove_file(&path2).ok();

    harness.respond(
        tag,
        ClientResult::Ok {
            value: ClientResponse::Done,
        },
    );

    assert!(
        harness.screen().join("\n").contains("[image:"),
        "a stale accept for the old image must not clear the chip of a different image \
         attached meanwhile"
    );
}

#[tokio::test]
async fn second_attach_is_rejected_with_a_remove_first_hint() {
    let chat = ChatId::from("c-second-attach");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    harness.command("chat.attach-image");
    let run = prompt_run(harness.actions()).expect("expected a prompt action");
    let path = write_temp_png("second-attach");
    let followups = run(path.to_str().unwrap().to_string());
    let mut value = None;
    for action in followups {
        if let Action::Message { value: v } = action {
            value = Some(v);
            break;
        }
    }
    harness.message(value.expect("expected a message action"));

    // A second attach while one is already pending (even still loading) must be rejected.
    harness.command("chat.attach-image");
    let actions = harness.actions();
    assert!(
        prompt_run(actions).is_none(),
        "a second attach must not open another prompt"
    );

    harness.command("chat.paste-image");
    let actions = harness.actions();
    assert!(actions.iter().any(|a| matches!(
        a,
        Action::Notice { level: gakode_contracts::NoticeLevel::Warn, text }
            if text.contains("Remove the current image first")
    )));

    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn remove_image_command_clears_the_chip_and_frees_the_slot() {
    let chat = ChatId::from("c-remove-image");
    let mut harness = Harness::new(Box::new(ChatView::new(chat)), 80, 24);
    let path = write_temp_png("remove-image");
    attach_image_path_and_wait(&mut harness, &path).await;
    std::fs::remove_file(&path).ok();
    assert!(harness.screen().join("\n").contains("[image:"));

    harness.command("chat.remove-image");
    assert!(!harness.screen().join("\n").contains("[image:"));

    // The slot is free again.
    let path2 = write_temp_png("remove-image-2");
    attach_image_path_and_wait(&mut harness, &path2).await;
    std::fs::remove_file(&path2).ok();
    assert!(harness.screen().join("\n").contains("[image:"));
}

fn multiple_question(chat: &ChatId, labels: &[&str]) -> AttentionItem {
    let options = labels
        .iter()
        .map(|label| QuestionOption {
            label: (*label).into(),
            description: Some(format!("about {label}")),
        })
        .collect();
    let mut item = question_item(chat, "Which ones?", options, true);
    if let AttentionBody::Question { multiple, .. } = &mut item.body {
        *multiple = true;
    }
    item
}

fn answers(harness: &mut Harness) -> Vec<String> {
    decide_requests(harness.requests())
        .into_iter()
        .map(|(_, decision)| match decision {
            Decision::Answer { text } => text,
            other => panic!("unexpected decision: {other:?}"),
        })
        .collect()
}

#[test]
fn a_multiple_question_answers_with_every_ticked_option() {
    let chat = ChatId::from("c-multi");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![multiple_question(&chat, &["one", "two", "three"])],
        ..Default::default()
    });
    harness.key("TAB j TAB TAB j TAB");
    let screen = harness.screen().join("\n");
    assert!(screen.contains("[x] one  about one"), "got: {screen}");
    assert!(screen.contains("[ ] two"), "got: {screen}");
    assert!(screen.contains("> [x] three"), "got: {screen}");
    harness.key("RET");
    assert_eq!(answers(&mut harness), ["one\nthree"]);
}

#[test]
fn a_multiple_question_sends_ticked_options_together_with_free_text() {
    let chat = ChatId::from("c-multi-free");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![multiple_question(&chat, &["one", "two"])],
        ..Default::default()
    });
    harness.key("TAB / o k RET");
    assert_eq!(answers(&mut harness), ["one\nok"]);
}

#[test]
fn a_multiple_question_with_nothing_ticked_answers_with_the_highlighted_option() {
    let chat = ChatId::from("c-multi-none");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![multiple_question(&chat, &["one", "two"])],
        ..Default::default()
    });
    harness.key("j RET");
    assert_eq!(answers(&mut harness), ["two"]);
}

#[test]
fn ticks_do_not_carry_over_to_the_next_question() {
    let chat = ChatId::from("c-multi-next");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let first = multiple_question(&chat, &["one", "two"]);
    let mut second = multiple_question(&chat, &["three", "four"]);
    second.at = 2;
    harness.overview(Overview {
        attention: vec![first, second.clone()],
        ..Default::default()
    });
    assert!(harness.screen().join("\n").contains("(1 of 2 pending)"));
    harness.key("TAB RET");
    harness.overview(Overview {
        attention: vec![second],
        ..Default::default()
    });
    harness.key("j RET");
    assert_eq!(answers(&mut harness), ["one", "four"]);
}

#[test]
fn a_question_with_many_options_shows_them_all_or_scrolls_to_the_highlighted_one() {
    let labels: Vec<String> = (0..12).map(|i| format!("choice-{i}")).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let chat = ChatId::from("c-multi-many");
    for (rows, all_fit) in [(30, true), (12, false)] {
        let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, rows);
        harness.overview(Overview {
            attention: vec![multiple_question(&chat, &labels)],
            ..Default::default()
        });
        let screen = harness.screen().join("\n");
        assert_eq!(screen.contains("choice-11"), all_fit, "got: {screen}");
        for _ in 0..11 {
            harness.key("j");
        }
        let screen = harness.screen().join("\n");
        assert!(screen.contains("> [ ] choice-11"), "got: {screen}");
    }
}

#[test]
fn toggle_allow_all_applies_at_once_when_jailed_and_asks_first_when_unjailed() {
    for jailed in [true, false] {
        let chat = ChatId::from("c-allow-all");
        let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
        let summary = chat_summary("c-allow-all", ChatState::Idle);
        let project = summary.project.clone();
        harness.push(Push::Chat {
            chat,
            item: ChatPush::Reset {
                snapshot: empty_snapshot(summary),
            },
        });
        harness.overview(Overview {
            projects: vec![gakode_contracts::ProjectSummary {
                id: project.clone(),
                jailed,
                ..gakode_contracts::testing::project_summary(
                    project.as_str(),
                    gakode_contracts::ProjectState::Ready,
                )
            }],
            ..Default::default()
        });
        harness.command("chat.toggle-allow-all");
        let mut actions = harness.actions();
        if !jailed {
            let Some(Action::Confirm { yes, .. }) = actions.pop() else {
                panic!("expected a confirmation");
            };
            actions = yes;
        }
        assert!(matches!(
            actions.as_slice(),
            [Action::Request {
                req: ClientRequest::ChatUpdate {
                    change: ChatChange::AllowAll { on: true },
                    ..
                },
                ..
            }]
        ));
    }
}

#[test]
fn allow_all_is_shown_in_the_header_and_toggles_off_without_asking() {
    let chat = ChatId::from("c-allow-all-on");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut summary = chat_summary("c-allow-all-on", ChatState::Idle);
    summary.allow_all = true;
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: empty_snapshot(summary),
        },
    });
    assert!(harness.screen()[0].contains("ALLOW ALL"));
    harness.command("chat.toggle-allow-all");
    assert!(matches!(
        harness.actions().as_slice(),
        [Action::Request {
            req: ClientRequest::ChatUpdate {
                change: ChatChange::AllowAll { on: false },
                ..
            },
            ..
        }]
    ));
}

// --- scrolling, copy and paste ---

fn user_text(text: &str) -> LogRecord {
    record(Message {
        role: Role::User,
        parts: vec![Part::Text { text: text.into() }],
    })
}

fn chat_with(chat: &ChatId, texts: &[String], cols: u16, rows: u16) -> Harness {
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), cols, rows);
    let mut snapshot = empty_snapshot(chat_summary(chat.as_str(), ChatState::Idle));
    snapshot.records = texts.iter().map(|text| user_text(text)).collect();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.screen();
    harness
}

fn numbered(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("line-{i:02}")).collect()
}

fn live(harness: &mut Harness, chat: &ChatId, text: &str) {
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::TextDelta { text: text.into() },
        },
    });
}

fn mouse(harness: &mut Harness, kind: MouseKind, button: MouseButton, row: usize, col: usize) {
    harness.input(InputEvent::Mouse {
        kind,
        button,
        row: row as u16,
        col: col as u16,
        mods: Mods::default(),
    });
}

fn wheel(harness: &mut Harness, kind: MouseKind) {
    mouse(harness, kind, MouseButton::None, 3, 3);
}

fn paste(harness: &mut Harness, text: &str) {
    harness.input(InputEvent::Paste { text: text.into() });
}

fn copied(harness: &mut Harness) -> Vec<String> {
    harness
        .actions()
        .into_iter()
        .filter_map(|action| match action {
            Action::Clipboard { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn find(harness: &mut Harness, needle: &str) -> (usize, usize) {
    let screen = harness.screen();
    screen
        .iter()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(needle)?;
            Some((row, line[..byte].chars().count()))
        })
        .unwrap_or_else(|| panic!("{needle} not on screen: {screen:?}"))
}

#[test]
fn the_wheel_scrolls_while_writing_and_the_bottom_follows_again() {
    let chat = ChatId::from("c-wheel");
    let mut harness = chat_with(&chat, &numbered(40), 80, 24);
    harness.key("i");
    assert!(harness.screen().join("\n").contains("line-39"));

    wheel(&mut harness, MouseKind::ScrollUp);
    let scrolled = harness.screen();
    assert!(!scrolled.join("\n").contains("line-39"));
    live(&mut harness, &chat, "streamed");
    assert_eq!(
        harness.screen(),
        scrolled,
        "new text must not move a reader"
    );

    for _ in 0..3 {
        wheel(&mut harness, MouseKind::ScrollDown);
    }
    assert!(harness.screen().join("\n").contains("streamed"));
    live(&mut harness, &chat, "\n\nmore\n\nfinal");
    assert!(harness.screen().join("\n").contains("final"));
}

#[test]
fn the_wheel_at_the_top_loads_older_history() {
    let chat = ChatId::from("c-wheel-history");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let mut snapshot = empty_snapshot(chat_summary("c-wheel-history", ChatState::Idle));
    snapshot.more_before = Some(100);
    snapshot.records = vec![user_text("one"), user_text("two")];
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });
    harness.requests();
    wheel(&mut harness, MouseKind::ScrollUp);
    assert!(matches!(
        harness.requests().as_slice(),
        [(_, ClientRequest::ChatHistory { before: 100, .. })]
    ));
}

#[test]
fn a_wrapped_message_taller_than_the_screen_can_be_read_row_by_row() {
    let words: Vec<String> = (0..200).map(|i| format!("word{i:03}")).collect();
    let chat = ChatId::from("c-tall");
    for (up, down) in [("k", "j"), ("Up", "Down")] {
        let mut harness = chat_with(&chat, &[words.join(" ")], 20, 24);
        assert!(
            harness.screen().join("\n").contains("word199"),
            "the end of the message is shown first"
        );
        let mut seen = harness.screen().join("\n");
        for _ in 0..150 {
            harness.key(up);
            seen += &harness.screen().join("\n");
        }
        assert!(harness.screen().join("\n").contains("word000"));
        for word in &words {
            assert!(seen.contains(word.as_str()), "{word} was never shown");
        }
        for _ in 0..150 {
            harness.key(down);
        }
        assert!(harness.screen().join("\n").contains("word199"));
        live(&mut harness, &chat, "streamed");
        assert!(harness.screen().join("\n").contains("streamed"));
    }
}

#[test]
fn keys_copy_from_the_transcript_even_while_text_streams_in() {
    let chat = ChatId::from("c-yank");
    let mut harness = chat_with(&chat, &["alpha beta".into(), "gamma".into()], 80, 24);
    // No "You" header line any more, so "g g" already lands on the first message.
    harness.key("g g V");
    live(&mut harness, &chat, "streamed");
    assert!(harness.screen().join("\n").contains("VISUAL"));
    harness.key("y");
    let text = copied(&mut harness);
    assert!(
        matches!(text.as_slice(), [text] if text.contains("alpha beta") && !text.contains("gamma")),
        "got: {text:?}"
    );
    harness.key("$ y i w");
    assert_eq!(copied(&mut harness), ["beta"]);
}

#[test]
fn copying_with_y_does_not_approve_a_pending_tool_call() {
    let chat = ChatId::from("c-yank-approval");
    let mut harness = chat_with(&chat, &["alpha".into()], 80, 24);
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "edit_file")],
        ..Default::default()
    });
    harness.key("V y");
    assert!(decide_requests(harness.requests()).is_empty());
    assert_eq!(copied(&mut harness).len(), 1);
    harness.key("y");
    assert_eq!(decide_requests(harness.requests()).len(), 1);
}

#[test]
fn dragging_copies_the_text_under_the_mouse_without_its_wrapping() {
    let chat = ChatId::from("c-drag");
    let text = "first second third fourth fifth";
    let mut harness = chat_with(&chat, &[text.into(), "你好 end".into()], 20, 24);
    let (from_row, from_col) = find(&mut harness, "second");
    let (to_row, to_col) = find(&mut harness, "fifth");
    assert!(to_row > from_row, "the message must wrap");

    mouse(
        &mut harness,
        MouseKind::Down,
        MouseButton::Left,
        from_row,
        from_col,
    );
    mouse(
        &mut harness,
        MouseKind::Drag,
        MouseButton::Left,
        to_row,
        to_col + 4,
    );
    mouse(
        &mut harness,
        MouseKind::Up,
        MouseButton::Left,
        to_row,
        to_col + 4,
    );
    assert_eq!(copied(&mut harness), ["second third fourth fifth"]);

    let (row, col) = find(&mut harness, "你");
    mouse(
        &mut harness,
        MouseKind::Down,
        MouseButton::Left,
        row,
        col + 2,
    );
    mouse(&mut harness, MouseKind::Drag, MouseButton::Left, row, 19);
    mouse(&mut harness, MouseKind::Up, MouseButton::Left, row, 19);
    assert_eq!(copied(&mut harness), ["好 end"]);

    mouse(&mut harness, MouseKind::Down, MouseButton::Left, row, col);
    mouse(&mut harness, MouseKind::Up, MouseButton::Left, row, col);
    assert!(copied(&mut harness).is_empty(), "a click copies nothing");
}

#[test]
fn a_multiline_paste_opens_the_prompt_and_grows_it_until_it_is_sent() {
    let chat = ChatId::from("c-paste");
    let mut harness = chat_with(&chat, &numbered(40), 80, 24);
    paste(&mut harness, "p1\rp2\r\np3\np4\rp5\rp6");
    let screen = harness.screen();
    assert!(screen.iter().any(|l| l.trim() == "> p1"), "p1: {screen:?}");
    for row in ["p2", "p3", "p4", "p5", "p6"] {
        assert!(screen.iter().any(|l| l.trim() == row), "{row}: {screen:?}");
    }
    assert!(screen.join("\n").contains("line-39"), "still at the bottom");

    harness.key("ESC RET");
    assert_eq!(
        sent_chat_input(&harness.actions()),
        Some(vec![Part::Text {
            text: "p1\np2\np3\np4\np5\np6".into()
        }])
    );
    let (title_row, _) = find(&mut harness, "NORMAL");
    assert_eq!(title_row, 20, "the prompt shrinks back");

    let long: Vec<String> = (0..50).map(|i| format!("row-{i:02}")).collect();
    paste(&mut harness, &long.join("\r"));
    let (title_row, _) = find(&mut harness, "NORMAL");
    assert_eq!(
        title_row, 11,
        "at most half of the pane, minus the footer's rule row"
    );
    assert!(harness.screen().join("\n").contains("row-49"));
}

#[test]
fn a_multiline_paste_into_a_free_text_answer_shows_every_line_and_is_sent() {
    let chat = ChatId::from("c-paste-answer");
    let mut harness = chat_with(&chat, &["hello".into()], 80, 24);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "why?", Vec::new(), true)],
        ..Default::default()
    });
    paste(&mut harness, "a1\ra2\ra3\ra4\ra5\ra6\ra7\ra8");
    let screen = harness.screen();
    assert!(
        screen.iter().any(|l| l.trim() == "Answer> a1"),
        "a1: {screen:?}"
    );
    for row in ["a2", "a8"] {
        assert!(screen.iter().any(|l| l.trim() == row), "{row}: {screen:?}");
    }
    harness.key("RET");
    let answers = decide_requests(harness.requests());
    assert!(matches!(
        answers.as_slice(),
        [(_, Decision::Answer { text })] if text == "a1\na2\na3\na4\na5\na6\na7\na8"
    ));
}
