use gakode_chatview::ChatView;

use gakode_contracts::{
    AttentionBody, AttentionItem, ClientRequest, Decision, Overview, QuestionOption, ToolDisplay,
};
use gakode_core::{AttentionId, ChatId, ProjectId};
use gakode_tui::{Action, Harness};

fn approval_item(chat: &ChatId, tool: &str) -> AttentionItem {
    AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: gakode_core::CallId::new(),
        at: 1,
        body: AttentionBody::Approval {
            tool: tool.into(),
            args: serde_json::json!({}),
            preview: None,
            reason: None,
        },
    }
}

fn question_item(chat: &ChatId, question: &str, options: Vec<QuestionOption>) -> AttentionItem {
    AttentionItem {
        id: AttentionId::new(),
        project: ProjectId::from("p-test"),
        chat: chat.clone(),
        root_chat: chat.clone(),
        agent: "lead".into(),
        call: gakode_core::CallId::new(),
        at: 1,
        body: AttentionBody::Question {
            question: question.into(),
            options,
            allow_freeform: true,
            multiple: false,
        },
    }
}

fn decide_requests(requests: Vec<(u64, ClientRequest)>) -> Vec<(AttentionId, Decision)> {
    requests
        .into_iter()
        .filter_map(|(_, req)| match req {
            ClientRequest::Decide { id, decision } => Some((id, decision)),
            _ => None,
        })
        .collect()
}

fn decide_from_actions(actions: Vec<Action>) -> Vec<(AttentionId, Decision)> {
    actions
        .into_iter()
        .filter_map(|a| match a {
            Action::Request {
                req: ClientRequest::Decide { id, decision },
                ..
            } => Some((id, decision)),
            _ => None,
        })
        .collect()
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

fn long_diff(lines: usize) -> String {
    (0..lines).map(|i| format!("+line {i}\n")).collect()
}

fn shell_item(chat: &ChatId, command: &str) -> AttentionItem {
    AttentionItem {
        body: AttentionBody::Approval {
            tool: "shell_command".into(),
            args: serde_json::json!({"command": command}),
            preview: None,
            reason: None,
        },
        ..approval_item(chat, "shell_command")
    }
}

fn reason_item(chat: &ChatId, reason: &str) -> AttentionItem {
    AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: None,
            reason: Some(reason.to_string()),
        },
        ..approval_item(chat, "edit_file")
    }
}

#[test]
fn accept_and_reject_stay_visible_with_a_long_diff() {
    for (width, height) in [(80, 24), (80, 10)] {
        let chat = ChatId::from("c-long-diff");
        let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
        let item = AttentionItem {
            body: AttentionBody::Approval {
                tool: "edit_file".into(),
                args: serde_json::json!({"path": "a.rs"}),
                preview: Some(ToolDisplay::Diff {
                    path: "a.rs".into(),
                    unified: long_diff(200),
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
        assert!(
            screen.contains("Accept (y)"),
            "at {width}x{height}: {screen}"
        );
        assert!(
            screen.contains("Reject (n)"),
            "at {width}x{height}: {screen}"
        );
    }
}

#[test]
fn a_cut_body_says_so() {
    let chat = ChatId::from("c-cut");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: Some(ToolDisplay::Diff {
                path: "a.rs".into(),
                unified: long_diff(200),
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
    assert!(
        screen.contains("more rows, open the tool call to read all"),
        "{screen}"
    );
    assert!(!screen.contains("read all."), "{screen}");
}

#[test]
fn remember_text_names_what_is_remembered() {
    let chat = ChatId::from("c-remember-exact");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "shell_command")],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("Accept and remember this exact command (Y)"),
        "{screen}"
    );

    let chat = ChatId::from("c-remember-tool");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "edit_file")],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("Accept and allow every edit_file call in this chat (Y)"),
        "{screen}"
    );
}

#[test]
fn reject_with_a_reason_sends_it() {
    let chat = ChatId::from("c-reason");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = approval_item(&chat, "edit_file");
    let item_id = item.id.clone();
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });

    harness.key("N");
    let run = prompt_run(harness.actions()).expect("N must open a reason prompt");
    let decides = decide_from_actions(run("do X instead".to_string()));

    assert_eq!(decides.len(), 1);
    assert_eq!(decides[0].0, item_id);
    match &decides[0].1 {
        Decision::Deny { reason } => assert_eq!(reason.as_deref(), Some("do X instead")),
        other => panic!("unexpected decision: {other:?}"),
    }
}

#[test]
fn cancel_denies_the_question() {
    let chat = ChatId::from("c-cancel-question");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let options = vec![
        QuestionOption {
            label: "Yes".into(),
            description: None,
        },
        QuestionOption {
            label: "No".into(),
            description: None,
        },
    ];
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Proceed?", options)],
        ..Default::default()
    });

    harness.key("ESC");

    let decides = decide_requests(harness.requests());
    assert_eq!(decides.len(), 1);
    match &decides[0].1 {
        Decision::Deny { reason } => {
            assert_eq!(reason.as_deref(), Some("The user cancelled the question"));
        }
        other => panic!("unexpected decision: {other:?}"),
    }
}

#[test]
fn the_answer_is_typed_after_answer_prefix() {
    let chat = ChatId::from("c-answer-prefix");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = question_item(&chat, "What should it be called?", Vec::new());
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });

    harness.key("h i");

    let screen = harness.screen().join("\n");
    assert!(screen.contains("Answer> hi"), "{screen}");
}

#[test]
fn the_free_text_draft_returns_once_the_question_is_gone() {
    let chat = ChatId::from("c-answer-gone");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "what now?", Vec::new())],
        ..Default::default()
    });
    harness.key("h i");
    assert!(harness.screen().join("\n").contains("Answer> hi"));

    // Answered elsewhere, or the turn stopped: the question is simply gone from the overview.
    harness.overview(Overview::default());
    let screen = harness.screen().join("\n");
    assert!(!screen.contains("Answer>"), "{screen}");

    harness.key("i o k ESC RET");
    let sent_to_draft = harness.actions().into_iter().any(|a| {
        matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatSend { .. },
                ..
            }
        )
    });
    assert!(
        sent_to_draft,
        "typing after the question is gone must reach the normal draft, not a stale answer"
    );
    assert!(decide_requests(harness.requests()).is_empty());
}

#[test]
fn the_cut_count_is_right_when_one_body_line_wraps_over_several_rows() {
    let chat = ChatId::from("c-wrap-cut");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 14);
    // indent (3) + "+" + 316 'x' = 320 chars, an exact 4 rows at width 80 with no blanks to
    // break on early, so the wrapped row count is unambiguous.
    let long_line = format!("+{}", "x".repeat(316));
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: Some(ToolDisplay::Diff {
                path: "a.rs".into(),
                unified: format!("{long_line}\n"),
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
    assert!(screen.contains("Accept (y)"), "{screen}");
    // Only 2 of the line's own 4 wrapped rows fit in the budget: the cut happens inside the
    // one long line, by row, not by dropping the whole line because it does not fit whole.
    assert!(
        screen.contains("xxxx"),
        "part of the wrapped line must still show: {screen}"
    );
    assert!(
        screen.contains("… 2 more rows, open the tool call to read all"),
        "{screen}"
    );
}

#[test]
fn a_multiline_shell_command_shows_one_row_per_source_line() {
    let chat = ChatId::from("c-multiline-cmd");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "shell_command".into(),
            args: serde_json::json!({"command": "echo ok # note\nrm -rf ~/x"}),
            preview: None,
            reason: None,
        },
        ..approval_item(&chat, "shell_command")
    };
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });
    let screen = harness.screen();
    let command_row = screen.iter().position(|l| l.contains("$ echo ok # note"));
    let continuation_row = screen.iter().position(|l| l.contains("rm -rf ~/x"));
    assert!(command_row.is_some(), "{screen:?}");
    assert!(continuation_row.is_some(), "{screen:?}");
    assert_ne!(
        command_row, continuation_row,
        "the two source lines must be on separate rows: {screen:?}"
    );
}

#[test]
fn a_long_reason_is_cut_after_the_choices_not_shown_before_them() {
    let chat = ChatId::from("c-long-reason");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 13);
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: None,
            reason: Some("r".repeat(500)),
        },
        ..approval_item(&chat, "edit_file")
    };
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Accept (y)"), "{screen}");
    assert!(screen.contains("Reject (n)"), "{screen}");
    assert!(
        screen.contains("rrrr"),
        "part of the reason must still show: {screen}"
    );
    assert!(
        !screen.contains("Tool: edit_file"),
        "the body must be the part that is fully cut here, not the reason: {screen}"
    );
    assert!(
        screen.contains("… 8 more rows, open the tool call to read all"),
        "{screen}"
    );
}

#[test]
fn accept_and_reject_survive_a_very_long_label() {
    for width in [20u16, 30, 40, 80] {
        for height in 8u16..=24 {
            let chat = ChatId::from("c-long-label");
            let item = AttentionItem {
                body: AttentionBody::Approval {
                    tool: "edit_file".into(),
                    args: serde_json::json!({"path": "x".repeat(200)}),
                    preview: None,
                    reason: None,
                },
                ..approval_item(&chat, "edit_file")
            };
            let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
            harness.overview(Overview {
                attention: vec![item],
                ..Default::default()
            });
            let screen = harness.screen().join("\n");
            assert!(
                screen.contains("Accept") && screen.contains("(y)"),
                "accept missing at {width}x{height}: {screen}"
            );
            assert!(
                screen.contains("Reject") && screen.contains("(n)"),
                "reject missing at {width}x{height}: {screen}"
            );
        }
    }
}

#[test]
fn the_remember_line_shows_invisible_characters_escaped() {
    let chat = ChatId::from("c-invisible-tool");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "too\u{202E}l")],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("<U+202E>"), "{screen}");
    assert!(!screen.contains('\u{202E}'), "{screen}");
}

#[test]
fn option_labels_and_descriptions_show_invisible_characters_escaped() {
    let chat = ChatId::from("c-invisible-option");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let options = vec![QuestionOption {
        label: "go\u{200B}od".into(),
        description: Some("desc\u{202E}ription".into()),
    }];
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Proceed?", options)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("<U+200B>"), "{screen}");
    assert!(screen.contains("<U+202E>"), "{screen}");
    assert!(
        !screen.contains('\u{200B}') && !screen.contains('\u{202E}'),
        "{screen}"
    );
}

/// A run of blanks that attaches to the end of a `wrap::row_starts` row must not be
/// re-wrapped into dozens of blank rows by the caller's own drawing, which would push the
/// real command off screen with no notice.
#[test]
fn a_huge_run_of_blanks_does_not_hide_the_text_that_follows_it() {
    let chat = ChatId::from("c-huge-blanks");
    let command = format!("echo ok{}; rm -rf ~/x", " ".repeat(5000));
    for (width, height) in [(80u16, 24u16), (80, 12)] {
        let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
        harness.overview(Overview {
            attention: vec![shell_item(&chat, &command)],
            ..Default::default()
        });
        let screen = harness.screen().join("\n");
        assert!(
            screen.contains("rm -rf ~/x"),
            "the real command after 5,000 blanks must still be shown, not swallowed by blank \
             rows, at {width}x{height}: {screen}"
        );
    }
}

/// Cutting a label by a raw cell budget instead of its own row boundaries could spill an
/// extra row into the choices below it, pushing both Reject lines off screen.
#[test]
fn fifty_character_words_in_the_label_do_not_push_reject_off_screen() {
    let chat = ChatId::from("c-fifty-char-words");
    let words: String = (0..4)
        .map(|i| ((b'a' + i) as char).to_string().repeat(50))
        .collect::<Vec<_>>()
        .join(" ");
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": words}),
            preview: None,
            reason: None,
        },
        ..approval_item(&chat, "edit_file")
    };
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 10);
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Reject (n)"), "{screen}");
    assert!(
        screen.contains("Reject and tell the agent what to do differently (N)"),
        "{screen}"
    );
}

/// Each source line is a distinct, counted marker, so the hidden count the notice reports can
/// be checked against how many markers are actually missing from the screen - independently
/// of how the panel itself computed that number.
#[test]
fn many_source_lines_are_counted_and_the_hidden_total_is_exact() {
    let chat = ChatId::from("c-many-lines");
    let total_lines = 40;
    let command_lines: Vec<String> = (0..total_lines).map(|i| format!("L{i:04}")).collect();
    let command = command_lines.join("\n");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 12);
    harness.overview(Overview {
        attention: vec![shell_item(&chat, &command)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Accept (y)"), "{screen}");
    assert!(screen.contains("Reject (n)"), "{screen}");

    let shown = command_lines
        .iter()
        .filter(|line| screen.contains(line.as_str()))
        .count();
    assert!(
        shown > 0 && shown < total_lines,
        "test setup must force a partial cut to be meaningful: {shown} of {total_lines} shown, \
         screen: {screen}"
    );

    let notice = screen
        .lines()
        .find(|l| l.contains("more rows, open the tool call to read all"))
        .unwrap_or_else(|| panic!("a red notice must say how many lines are hidden: {screen}"));
    let hidden: usize = notice
        .trim()
        .trim_start_matches('…')
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("the notice must start with a number: {notice:?}"));
    assert_eq!(
        hidden,
        total_lines - shown,
        "the notice's hidden count must match exactly how many source lines are missing: {screen}"
    );
}

#[test]
fn several_pending_items_keep_accept_and_reject_visible() {
    let chat = ChatId::from("c-several-pending");
    let items: Vec<AttentionItem> = (0..4).map(|_| approval_item(&chat, "edit_file")).collect();
    for (width, height) in [(80u16, 24u16), (20, 8)] {
        let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
        harness.overview(Overview {
            attention: items.clone(),
            ..Default::default()
        });
        let screen = harness.screen().join("\n");
        assert!(
            screen.contains("Accept") && screen.contains("(y)"),
            "{width}x{height}: {screen}"
        );
        assert!(
            screen.contains("Reject") && screen.contains("(n)"),
            "{width}x{height}: {screen}"
        );
    }
}

/// Widths 20 to 120 and heights 8 to 30, stepped rather than enumerated one by one to keep
/// the run time reasonable, across several kinds of content: no blanks at all, 50-character
/// words, many short words, a long run of blanks, wide characters and a long reason. Every
/// combination must keep Accept and Reject on screen, and show either the content's own
/// tail marker or the red notice that says it could not.
#[test]
fn accept_and_reject_and_the_tail_or_notice_survive_every_size() {
    let chat = ChatId::from("c-exhaustive");
    let marker = "ZEND";
    let widths = [20u16, 40, 80, 120];
    let heights = [8u16, 14, 20, 30];

    let fifty_words: String = (0..4)
        .map(|i| ((b'a' + i) as char).to_string().repeat(50))
        .collect::<Vec<_>>()
        .join(" ");
    let short_words: String = (0..40)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let wide_chars: String = "你好世界".repeat(30);
    let commands: Vec<(&str, String)> = vec![
        ("no_blanks", format!("{}{marker}", "x".repeat(300))),
        ("fifty_char_words", format!("{fifty_words} {marker}")),
        ("short_words", format!("{short_words} {marker}")),
        ("wide_characters", format!("{wide_chars}{marker}")),
        (
            "thousands_of_blanks",
            format!("start{}{marker}", " ".repeat(3000)),
        ),
    ];

    for (name, command) in &commands {
        for &width in &widths {
            for &height in &heights {
                let mut harness =
                    Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
                harness.overview(Overview {
                    attention: vec![shell_item(&chat, command)],
                    ..Default::default()
                });
                assert_survives(name, width, height, &harness_screen(&mut harness), marker);
            }
        }
    }

    let long_reason = format!("{}{marker}", "r".repeat(2000));
    for &width in &widths {
        for &height in &heights {
            let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
            harness.overview(Overview {
                attention: vec![reason_item(&chat, &long_reason)],
                ..Default::default()
            });
            assert_survives(
                "long_reason",
                width,
                height,
                &harness_screen(&mut harness),
                marker,
            );
        }
    }
}

fn harness_screen(harness: &mut Harness) -> String {
    harness.screen().join("\n")
}

fn assert_survives(name: &str, width: u16, height: u16, screen: &str, marker: &str) {
    assert!(
        screen.contains("Accept") && screen.contains("(y)"),
        "{name} at {width}x{height}: Accept missing: {screen}"
    );
    assert!(
        screen.contains("Reject") && screen.contains("(n)"),
        "{name} at {width}x{height}: Reject missing: {screen}"
    );
    assert!(
        screen.contains(marker) || screen.contains("more rows"),
        "{name} at {width}x{height}: neither the tail marker nor a notice is shown: {screen}"
    );
}

/// A tab is a control character `gakode_core::sanitize` deliberately keeps (unlike most
/// others), so it reaches the panel from a command, a diff, an argument, a reason and an
/// option exactly as typed; ratatui gives a raw tab one screen cell and lets the terminal
/// jump to its own tab stop, which can hide whatever follows it with no notice at all.
#[test]
fn tabs_never_reach_the_screen_as_raw_control_characters() {
    let chat = ChatId::from("c-tabs");
    let tab = "\t";
    let marker = "AFTERTAB";

    let command = format!("echo ok{}{marker}", tab.repeat(10));
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![shell_item(&chat, &command)],
        ..Default::default()
    });
    assert_tabs_gone_and_text_visible("command", &mut harness, marker);

    let diff_item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: Some(ToolDisplay::Diff {
                path: "a.rs".into(),
                unified: format!("+before{tab}{marker}\n"),
            }),
            reason: None,
        },
        ..approval_item(&chat, "edit_file")
    };
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![diff_item],
        ..Default::default()
    });
    assert_tabs_gone_and_text_visible("diff", &mut harness, marker);

    let mcp_item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "mcp_server__do_thing".into(),
            args: serde_json::json!({"query": format!("before{tab}{marker}")}),
            preview: None,
            reason: None,
        },
        ..approval_item(&chat, "mcp_server__do_thing")
    };
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![mcp_item],
        ..Default::default()
    });
    assert_tabs_gone_and_text_visible("mcp argument", &mut harness, marker);

    let reason = format!("before{tab}{marker}");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![reason_item(&chat, &reason)],
        ..Default::default()
    });
    assert_tabs_gone_and_text_visible("reason", &mut harness, marker);

    let options = vec![QuestionOption {
        label: format!("before{tab}{marker}"),
        description: None,
    }];
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Proceed?", options)],
        ..Default::default()
    });
    assert_tabs_gone_and_text_visible("option", &mut harness, marker);
}

fn assert_tabs_gone_and_text_visible(name: &str, harness: &mut Harness, marker: &str) {
    let screen = harness.screen().join("\n");
    assert!(
        !screen.contains('\t'),
        "{name}: a raw tab reached the screen: {screen:?}"
    );
    assert!(
        screen.contains(marker) || screen.contains("more rows") || screen.contains("more options"),
        "{name}: the text after the tabs must still be visible, or a notice must say it is not: \
         {screen}"
    );
}

/// Forces the compact fallback with no room left for a separate notice row: the fact that
/// the label or body is cut must still land somewhere, spliced onto the compact row itself
/// without crowding out either key.
#[test]
fn a_cut_marker_survives_on_the_compact_row_when_no_separate_row_fits() {
    let chat = ChatId::from("c-compact-cut");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 40, 5);
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "edit_file")],
        ..Default::default()
    });
    let screen = harness.screen();
    let compact_row = screen
        .iter()
        .find(|l| l.contains("Accept (y)") && l.contains("Reject (n)"))
        .unwrap_or_else(|| {
            panic!("the compact Accept/Reject row must be on one screen row: {screen:?}")
        });
    assert!(
        compact_row.contains('…'),
        "the cut marker must be spliced onto that same row, not dropped: {screen:?}"
    );
}

/// Each option's own unique marker is an independently checkable fact about which options
/// are actually on screen, so the notice's hidden count can be verified against reality
/// instead of against the panel's own arithmetic.
fn sweep_options(n: usize) -> Vec<QuestionOption> {
    (0..n)
        .map(|i| QuestionOption {
            label: format!("OPT{i:03}"),
            description: Some("d".repeat(60)),
        })
        .collect()
}

#[test]
fn many_hidden_options_are_counted_and_the_hidden_total_is_exact() {
    let chat = ChatId::from("c-many-options");
    let total = 50;
    let options = sweep_options(total);
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 40, 12);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick one", options.clone())],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("Cancel"), "{screen}");
    assert!(
        screen.contains("OPT000"),
        "the selected (first) option must show: {screen}"
    );

    let shown = options
        .iter()
        .filter(|o| screen.contains(o.label.as_str()))
        .count();
    assert!(
        shown > 0 && shown < total,
        "test setup must force a partial cut to be meaningful: {shown} of {total}, {screen}"
    );

    let notice = screen
        .lines()
        .find(|l| l.contains("more options"))
        .unwrap_or_else(|| panic!("a notice must say how many options are hidden: {screen}"));
    let hidden: usize = notice
        .trim()
        .trim_start_matches('…')
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("the notice must start with a number: {notice:?}"));
    assert_eq!(
        hidden,
        total - shown,
        "the hidden count must match exactly how many options are missing: {screen}"
    );
}

/// Widths 20 to 120, heights 8 to 30, 1 to 60 options with long descriptions, and the
/// selection moved to the first, middle and last option: Cancel and the selected option's
/// own marker must never be pushed off screen, whatever the pane size or option count.
#[test]
fn cancel_and_the_selected_option_survive_the_size_and_count_sweep() {
    let chat = ChatId::from("c-question-size-sweep");
    let widths = [20u16, 40, 80, 120];
    let heights = [8u16, 14, 20, 30];
    let counts = [1usize, 5, 30, 60];

    for &n in &counts {
        let options = sweep_options(n);
        for moves in [0, n / 2, n.saturating_sub(1)] {
            let marker = format!("OPT{moves:03}");
            for &width in &widths {
                for &height in &heights {
                    let mut harness =
                        Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
                    harness.overview(Overview {
                        attention: vec![question_item(&chat, "Pick one", options.clone())],
                        ..Default::default()
                    });
                    if moves > 0 {
                        harness.key(&"j ".repeat(moves));
                    }
                    let screen = harness.screen().join("\n");
                    assert!(
                        screen.contains("Cancel"),
                        "n={n} moves={moves} at {width}x{height}: Cancel missing: {screen}"
                    );
                    assert!(
                        screen.contains(&marker),
                        "n={n} moves={moves} at {width}x{height}: selected marker {marker} \
                         missing: {screen}"
                    );
                }
            }
        }
    }
}

/// A hand-typed or hook-provided reason can contain its own line breaks; each source line
/// must stay its own row, not be glued to the next one.
#[test]
fn a_multiline_reason_shows_one_row_per_source_line() {
    let chat = ChatId::from("c-multiline-reason");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let item = AttentionItem {
        body: AttentionBody::Approval {
            tool: "edit_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
            preview: None,
            reason: Some("first reason line\nsecond reason line".to_string()),
        },
        ..approval_item(&chat, "edit_file")
    };
    harness.overview(Overview {
        attention: vec![item],
        ..Default::default()
    });
    let screen = harness.screen();
    let first = screen.iter().position(|l| l.contains("first reason line"));
    let second = screen.iter().position(|l| l.contains("second reason line"));
    assert!(first.is_some() && second.is_some(), "{screen:?}");
    assert_ne!(
        first, second,
        "each source line of the reason must be its own row: {screen:?}"
    );
}

/// A question's text can also contain its own line breaks; each source line must stay its
/// own row too, the same as a reason or a command.
#[test]
fn a_multiline_question_shows_one_row_per_source_line() {
    let chat = ChatId::from("c-multiline-question");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let options = vec![
        QuestionOption {
            label: "Yes".into(),
            description: None,
        },
        QuestionOption {
            label: "No".into(),
            description: None,
        },
    ];
    harness.overview(Overview {
        attention: vec![question_item(
            &chat,
            "first question line\nsecond question line",
            options,
        )],
        ..Default::default()
    });
    let screen = harness.screen();
    let first = screen
        .iter()
        .position(|l| l.contains("first question line"));
    let second = screen
        .iter()
        .position(|l| l.contains("second question line"));
    assert!(first.is_some() && second.is_some(), "{screen:?}");
    assert_ne!(
        first, second,
        "each source line of the question must be its own row: {screen:?}"
    );
}

/// True once both the key that accepts and the key that rejects are visible somewhere on
/// screen, in whichever of the key line's own wordings actually fit: every wording keeps
/// both keys, so checking for any one of them is enough regardless of which was picked.
fn approval_keys_visible(screen: &str) -> bool {
    let accept = screen.contains("(y)") || screen.contains("y accept") || screen.contains("y/n");
    let reject = screen.contains("(n)") || screen.contains("n reject") || screen.contains("y/n");
    accept && reject
}

/// Widths 16, 20, 26, 33, 40, 50, 60, 80 and 120, and heights 5 through 30 stepped the same
/// way, to keep the run time reasonable while still covering both ranges end to end. Every
/// combination must show both decision keys; when something besides them is cut, either the
/// content's own tail marker or a cut notice (`more rows` or `…`) must say so.
#[test]
fn approval_screens_across_the_size_grid_always_show_both_keys_and_mark_any_cut() {
    let chat = ChatId::from("c-approval-grid");
    let widths = [16u16, 20, 26, 33, 40, 50, 60, 80, 120];
    let heights = [5u16, 6, 7, 8, 10, 13, 17, 22, 30];
    let marker = "ZEND";

    let variants: Vec<(&str, Vec<AttentionItem>)> = vec![
        ("short", vec![approval_item(&chat, "edit_file")]),
        (
            "long_label",
            vec![AttentionItem {
                body: AttentionBody::Approval {
                    tool: "edit_file".into(),
                    args: serde_json::json!({"path": format!("{}{marker}", "x".repeat(200))}),
                    preview: None,
                    reason: None,
                },
                ..approval_item(&chat, "edit_file")
            }],
        ),
        (
            "long_body",
            vec![AttentionItem {
                body: AttentionBody::Approval {
                    tool: "edit_file".into(),
                    args: serde_json::json!({"path": "a.rs"}),
                    preview: Some(ToolDisplay::Diff {
                        path: "a.rs".into(),
                        unified: format!("{}+tail {marker}\n", long_diff(200)),
                    }),
                    reason: None,
                },
                ..approval_item(&chat, "edit_file")
            }],
        ),
        (
            "long_reason",
            vec![reason_item(&chat, &format!("{}{marker}", "r".repeat(2000)))],
        ),
        (
            "several_pending",
            (0..4).map(|_| approval_item(&chat, "edit_file")).collect(),
        ),
    ];

    for (name, items) in &variants {
        for &width in &widths {
            for &height in &heights {
                let mut harness =
                    Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
                harness.overview(Overview {
                    attention: items.clone(),
                    ..Default::default()
                });
                let screen = harness.screen().join("\n");
                assert!(
                    approval_keys_visible(&screen),
                    "{name} at {width}x{height}: both decision keys must be visible: {screen}"
                );
                if matches!(*name, "long_label" | "long_body" | "long_reason") {
                    assert!(
                        screen.contains(marker)
                            || screen.contains("more rows")
                            || screen.contains('…'),
                        "{name} at {width}x{height}: neither the tail marker nor a cut notice \
                         is shown: {screen}"
                    );
                }
            }
        }
    }
}

/// At 20x5 the key line itself wants two rows ("Accept (y)" then "Reject (n)") but only
/// one row is granted; both keys must still be visible, in whatever shorter wording fits.
#[test]
fn both_decision_keys_survive_a_20_by_5_approval() {
    let chat = ChatId::from("c-20x5");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 20, 5);
    harness.overview(Overview {
        attention: vec![approval_item(&chat, "edit_file")],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(approval_keys_visible(&screen), "{screen}");
}

/// Same stepped grid as the approval sweep. Every combination must show either Cancel or
/// ESC, and the selected option's own marker when there are options; with three panel rows
/// or more (height 7 and up) part of the question itself must also be visible. When an
/// option is hidden, the row carrying Cancel/ESC must say so or carry `…`, checked on that
/// row specifically so it cannot be confused with a cut question's own `…`.
#[test]
fn question_screens_across_the_size_grid_always_show_the_selected_option_and_cancel() {
    let chat = ChatId::from("c-question-grid");
    let widths = [16u16, 20, 26, 33, 40, 50, 60, 80, 120];
    let heights = [5u16, 6, 7, 8, 10, 13, 17, 22, 30];

    struct Variant {
        name: &'static str,
        question: String,
        options: Vec<QuestionOption>,
        extra_pending: usize,
    }

    let thirty_lines: String = (0..30)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");

    let variants = vec![
        Variant {
            name: "one_option",
            question: "Pick one?".into(),
            options: sweep_options(1),
            extra_pending: 0,
        },
        Variant {
            name: "two_options",
            question: "Pick one?".into(),
            options: sweep_options(2),
            extra_pending: 0,
        },
        Variant {
            name: "forty_options",
            question: "Pick one?".into(),
            options: sweep_options(40),
            extra_pending: 0,
        },
        Variant {
            name: "long_description",
            question: "Pick one?".into(),
            options: (0..5)
                .map(|i| QuestionOption {
                    label: format!("OPT{i:03}"),
                    description: Some("d".repeat(650)),
                })
                .collect(),
            extra_pending: 0,
        },
        Variant {
            name: "thirty_line_question",
            question: thirty_lines,
            options: sweep_options(3),
            extra_pending: 0,
        },
        Variant {
            name: "no_options_alone",
            question: "Pick a name?".into(),
            options: Vec::new(),
            extra_pending: 0,
        },
        Variant {
            name: "no_options_several_pending",
            question: "Pick a name?".into(),
            options: Vec::new(),
            extra_pending: 3,
        },
    ];

    for variant in &variants {
        let n = variant.options.len();
        let mut positions = vec![0, n / 2, n.saturating_sub(1)];
        positions.sort_unstable();
        positions.dedup();
        for &selected in &positions {
            let marker = format!("OPT{selected:03}");
            for &width in &widths {
                for &height in &heights {
                    let mut harness =
                        Harness::new(Box::new(ChatView::new(chat.clone())), width, height);
                    let mut attention = vec![question_item(
                        &chat,
                        &variant.question,
                        variant.options.clone(),
                    )];
                    attention.extend(
                        (0..variant.extra_pending).map(|_| approval_item(&chat, "edit_file")),
                    );
                    harness.overview(Overview {
                        attention,
                        ..Default::default()
                    });
                    if selected > 0 {
                        harness.key(&"j ".repeat(selected));
                    }
                    let screen = harness.screen().join("\n");
                    if !variant.options.is_empty() {
                        assert!(
                            screen.contains(&marker),
                            "{} selected={selected} at {width}x{height}: selected option \
                             marker missing: {screen}",
                            variant.name
                        );
                    }
                    assert!(
                        screen.contains("Cancel") || screen.contains("ESC"),
                        "{} selected={selected} at {width}x{height}: neither Cancel nor ESC \
                         is shown: {screen}",
                        variant.name
                    );
                    let ceiling = usize::from(height.saturating_sub(4));
                    if ceiling >= 3 {
                        assert!(
                            screen.contains("Q:"),
                            "{} selected={selected} at {width}x{height}: no part of the \
                             question is visible even though the panel has {ceiling} rows: \
                             {screen}",
                            variant.name
                        );
                    }
                    if ceiling >= 2 {
                        let shown = variant
                            .options
                            .iter()
                            .filter(|o| screen.contains(o.label.as_str()))
                            .count();
                        if shown < variant.options.len() {
                            // A full or short wording always says "more" somewhere (one
                            // word, so word-wrap never splits it even at narrow widths); a
                            // bare `…` only ever replaces that wording on the Cancel/ESC
                            // row, so checking it there cannot be confused with the `…` a
                            // cut question ends with on its own, different, row.
                            let cancel_row = screen
                                .lines()
                                .find(|l| l.contains("Cancel") || l.contains("ESC"));
                            let on_cancel_row =
                                cancel_row.is_some_and(|l| l.contains("more") || l.contains('…'));
                            assert!(
                                on_cancel_row || screen.contains("more"),
                                "{} selected={selected} at {width}x{height}: an option is \
                                 hidden but neither a count nor the Cancel row's … says so: \
                                 {screen}",
                                variant.name
                            );
                        }
                    }
                    if ceiling == 1 {
                        // Cancel or ESC is merged onto the question's or the selected
                        // option's own row here. Whether anything is actually missing is
                        // read off the screen itself (is the question's or the chosen
                        // option's full text still there, are all options shown), not off
                        // an internal flag, and compared against whether `…` is present.
                        let question_shown = screen.contains(variant.question.as_str());
                        let (label_shown, desc_shown, all_options_shown) =
                            if variant.options.is_empty() {
                                (true, true, true)
                            } else {
                                let chosen =
                                    &variant.options[selected.min(variant.options.len() - 1)];
                                let shown_count = variant
                                    .options
                                    .iter()
                                    .filter(|o| screen.contains(o.label.as_str()))
                                    .count();
                                (
                                    screen.contains(chosen.label.as_str()),
                                    chosen
                                        .description
                                        .as_ref()
                                        .is_none_or(|d| screen.contains(d.as_str())),
                                    shown_count >= variant.options.len(),
                                )
                            };
                        let missing =
                            !question_shown || !label_shown || !desc_shown || !all_options_shown;
                        let cancel_row = screen
                            .lines()
                            .find(|l| l.contains("Cancel") || l.contains("ESC"));
                        let has_ellipsis = cancel_row.is_some_and(|l| l.contains('…'));
                        assert_eq!(
                            missing, has_ellipsis,
                            "{} selected={selected} at {width}x{height}: missing={missing} \
                             but `…` present={has_ellipsis}: {screen}",
                            variant.name
                        );
                    }
                }
            }
        }
    }
}

/// An 80x14 question whose selected option carries a 650-character description must still
/// show the option and Cancel, not be pushed off by the description.
#[test]
fn an_80_by_14_question_with_a_650_character_description_shows_the_option_and_cancel() {
    let chat = ChatId::from("c-80x14-long-desc");
    let options = vec![
        QuestionOption {
            label: "OPT000".into(),
            description: Some("d".repeat(650)),
        },
        QuestionOption {
            label: "OPT001".into(),
            description: Some("d".repeat(650)),
        },
    ];
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 14);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick one?", options)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains("OPT000"), "{screen}");
    assert!(
        screen.contains("Cancel") || screen.contains("ESC"),
        "{screen}"
    );
}

/// At 80x7 with five short options, only the question, the first option and Cancel fit,
/// with no row left over for a separate notice about the other four.
#[test]
fn a_hidden_options_count_appears_on_the_cancel_row_at_80_by_7_with_five_options() {
    let chat = ChatId::from("c-80x7-five-options");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 7);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick one?", sweep_options(5))],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let cancel_row = screen
        .lines()
        .find(|l| l.contains("Cancel") || l.contains("ESC"));
    assert!(
        cancel_row.is_some_and(|l| l.contains("more options") || l.contains('…')),
        "{screen}"
    );
}

/// At 80x14 with two options, the selected one's own description takes just enough rows
/// that nothing is left over for a separate notice about the other option.
#[test]
fn a_hidden_options_count_appears_on_the_cancel_row_at_80_by_14_with_a_tall_selected_option() {
    let chat = ChatId::from("c-80x14-tall-option");
    let options = vec![
        QuestionOption {
            label: "OPT000".into(),
            description: Some("d".repeat(600)),
        },
        QuestionOption {
            label: "OPT001".into(),
            description: None,
        },
    ];
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 14);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick one?", options)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let cancel_row = screen
        .lines()
        .find(|l| l.contains("Cancel") || l.contains("ESC"));
    assert!(
        cancel_row.is_some_and(|l| l.contains("more options") || l.contains('…')),
        "{screen}"
    );
}

/// A pane too short for even Cancel's own row merges it onto the question's last (cut)
/// row: the cut mark must stand right before Cancel or ESC, not be overwritten by it.
#[test]
fn a_long_question_without_options_keeps_its_ellipsis_directly_before_cancel_at_height_5() {
    let chat = ChatId::from("c-no-options-cut-cancel");
    let question = "a ".repeat(150);
    for &width in &[20u16, 80] {
        let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), width, 5);
        harness.overview(Overview {
            attention: vec![question_item(&chat, &question, Vec::new())],
            ..Default::default()
        });
        let screen = harness.screen().join("\n");
        let cancel_row = screen
            .lines()
            .find(|l| l.contains("Cancel") || l.contains("ESC"));
        assert!(
            cancel_row.is_some_and(|l| l.contains("… Cancel") || l.contains("… ESC")),
            "width={width}: {screen}"
        );
    }
}

/// Same merge, but for the selected option's own row when it alone is long enough to be
/// cut: cutting the option and merging Cancel onto it must still be one combined decision.
#[test]
fn a_long_selected_option_keeps_its_ellipsis_directly_before_cancel_at_20_by_5() {
    let chat = ChatId::from("c-long-option-cut-cancel");
    let options = vec![QuestionOption {
        label: "Opt0".into(),
        description: Some("a ".repeat(100)),
    }];
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 20, 5);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick one?", options)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let cancel_row = screen
        .lines()
        .find(|l| l.contains("Cancel") || l.contains("ESC"));
    assert!(
        cancel_row.is_some_and(|l| l.contains("… Cancel") || l.contains("… ESC")),
        "{screen}"
    );
}

/// Five short options still hide four of them at this height even though the selected
/// one's own text is not itself cut, so the merged row must say so too.
#[test]
fn five_short_options_keep_an_ellipsis_directly_before_cancel_at_80_by_5() {
    let chat = ChatId::from("c-five-short-options-cancel");
    let options: Vec<QuestionOption> = (0..5)
        .map(|i| QuestionOption {
            label: format!("Opt{i}"),
            description: None,
        })
        .collect();
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 5);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick one?", options)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let cancel_row = screen
        .lines()
        .find(|l| l.contains("Cancel") || l.contains("ESC"));
    assert!(
        cancel_row.is_some_and(|l| l.contains("… Cancel") || l.contains("… ESC")),
        "{screen}"
    );
}

/// With one short option and a short question, the option itself and its own text are
/// not cut, but the question is still dropped entirely to make room for Cancel: `…` must
/// still appear, even with nothing else to count as hidden.
#[test]
fn one_short_option_and_a_short_question_still_marks_the_question_as_hidden_at_80_by_5() {
    let chat = ChatId::from("c-question-always-hidden-cancel");
    let options = vec![QuestionOption {
        label: "Opt0".into(),
        description: None,
    }];
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 5);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick?", options)],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    assert!(screen.contains('…'), "{screen}");
    assert!(!screen.contains("Pick?"), "{screen}");
}

/// At 16x5 "Q: Pick a name?" (15 cells) does not fit beside " Cancel" (7) or " ESC" (4)
/// without being cut: the row must show the cut, not silently trim the question away.
#[test]
fn a_16_by_5_question_without_options_cuts_and_marks_the_row() {
    let chat = ChatId::from("c-16x5-no-options-cut");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 16, 5);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Pick a name?", Vec::new())],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("Cancel") || l.contains("ESC"))
        .unwrap_or_else(|| panic!("no Cancel/ESC row: {screen}"));
    assert_eq!(row, "Q: Pick … Cancel");
}

/// At width 5, " Cancel" (7 cells) cannot fit even together with the ellipsis, so the
/// shorter " ESC" form must be used instead, still with the cut marked.
#[test]
fn a_5_wide_question_without_options_falls_back_to_the_esc_form() {
    let chat = ChatId::from("c-5-wide-esc-cut");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 5, 5);
    harness.overview(Overview {
        attention: vec![question_item(&chat, "Hi", Vec::new())],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("ESC"))
        .unwrap_or_else(|| panic!("no ESC row: {screen}"));
    assert_eq!(row, "… ESC");
}

/// Wide (double-cell) characters must be cut by whole grapheme, never split in the
/// middle, and the cut must still be marked: cell-width-aware trimming, not byte or char
/// counting.
#[test]
fn a_cut_with_wide_characters_never_splits_a_character_and_still_marks_the_cut() {
    let chat = ChatId::from("c-wide-char-cut");
    let question = "你好吗你好吗你好吗".to_string();
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 16, 5);
    harness.overview(Overview {
        attention: vec![question_item(&chat, &question, Vec::new())],
        ..Default::default()
    });
    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("Cancel") || l.contains("ESC"))
        .unwrap_or_else(|| panic!("no Cancel/ESC row: {screen}"));
    assert!(
        row.contains('…'),
        "a question this long must be marked as cut: {row:?}"
    );
    assert!(
        !row.contains('\u{FFFD}'),
        "a wide character must never be split: {row:?}"
    );
    assert!(
        !row.contains(question.as_str()),
        "the full question must not fit: {row:?}"
    );
}
