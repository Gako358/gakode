//! Behavioural tests for live marks, elapsed times, preparing lines and live sub-agents in
//! the chat transcript, driven through the public `View` trait exactly as `tests/behavior.rs`
//! does.

use gakode_chatview::ChatView;
use gakode_contracts::testing::chat_summary;
use gakode_contracts::{
    AttentionBody, AttentionItem, ChatPush, ChatSnapshot, ChatState, ChatSummary, ClientRequest,
    FinishKind, LiveEvent, LogBody, LogRecord, Message, Overview, Part, Push, Role, ToolCall,
    ToolDisplay, ToolResult, ToolStatus,
};
use gakode_core::{AttentionId, CallId, ChatId, ProjectId, TurnId};
use gakode_tui::{Harness, format_tokens};

fn empty_snapshot(summary: ChatSummary) -> ChatSnapshot {
    ChatSnapshot {
        summary,
        records: Vec::new(),
        more_before: None,
        live_text: String::new(),
        live_reasoning: String::new(),
    }
}

fn record_at(seq: u64, at: u64, body: LogBody) -> LogRecord {
    LogRecord {
        v: 1,
        seq,
        at,
        body,
    }
}

fn message_record(seq: u64, at: u64, message: Message) -> LogRecord {
    record_at(
        seq,
        at,
        LogBody::Message {
            turn: TurnId::new(),
            message,
        },
    )
}

fn call_record(seq: u64, at: u64, call: ToolCall) -> LogRecord {
    message_record(
        seq,
        at,
        Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { call }],
        },
    )
}

fn output_record(seq: u64, at: u64, call_id: CallId, result: ToolResult) -> LogRecord {
    message_record(
        seq,
        at,
        Message {
            role: Role::User,
            parts: vec![Part::ToolOutput {
                call_id,
                provider_id: "1".into(),
                result,
            }],
        },
    )
}

fn read_file_call(call: CallId, path: &str) -> ToolCall {
    ToolCall {
        id: call,
        provider_id: "1".into(),
        name: "read_file".into(),
        args: serde_json::json!({ "path": path }),
    }
}

fn agent_call(call: CallId) -> ToolCall {
    ToolCall {
        id: call,
        provider_id: "1".into(),
        name: "spawn_agent".into(),
        args: serde_json::json!({ "agent": "explorer", "task": "look" }),
    }
}

fn agent_result(chat: ChatId) -> ToolResult {
    ToolResult {
        status: ToolStatus::Ok,
        content: Vec::new(),
        display: Some(ToolDisplay::Agent { chat }),
    }
}

fn running(chat: &ChatId, call: &CallId, name: &str, detail: &str) -> Push {
    Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolRunning {
                call: call.clone(),
                name: name.into(),
                detail: detail.into(),
            },
        },
    }
}

fn tool_done(chat: &ChatId, call: &CallId, status: ToolStatus, duration_ms: u64) -> Push {
    Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolDone {
                call: call.clone(),
                status,
                duration_ms,
            },
        },
    }
}

fn agent_started(chat: &ChatId, call: &CallId, child: &ChatId) -> Push {
    Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::AgentStarted {
                call: call.clone(),
                chat: child.clone(),
            },
        },
    }
}

fn agent_progress(
    chat: &ChatId,
    call: &CallId,
    steps: u32,
    context_used: Option<u64>,
    context_limit: Option<u64>,
) -> Push {
    Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::AgentProgress {
                call: call.clone(),
                steps,
                context_used,
                context_limit,
            },
        },
    }
}

fn watch_chats(requests: Vec<(u64, ClientRequest)>) -> Vec<ChatId> {
    requests
        .into_iter()
        .filter_map(|(_, req)| match req {
            ClientRequest::ChatWatch { chat } => Some(chat),
            _ => None,
        })
        .collect()
}

fn unwatch_chats(requests: Vec<(u64, ClientRequest)>) -> Vec<ChatId> {
    requests
        .into_iter()
        .filter_map(|(_, req)| match req {
            ClientRequest::ChatUnwatch { chat } => Some(chat),
            _ => None,
        })
        .collect()
}

#[test]
fn a_committed_running_call_is_shown_once() {
    // Idle keeps the footer's own progress text (which also reads `running_text`) from
    // showing the same label a second time, so a plain substring count stays meaningful.
    let chat = ChatId::from("c-once");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-once", ChatState::Idle)),
        },
    });
    harness.push(running(&chat, &call, "gakode__read_file", "Reading lib.rs"));
    let screen = harness.screen().join("\n");
    assert_eq!(screen.matches("Reading lib.rs").count(), 1);

    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: call_record(1, 0, read_file_call(call, "lib.rs")),
        },
    });
    let screen = harness.screen().join("\n");
    assert_eq!(
        screen.matches("Reading lib.rs").count(),
        1,
        "the call must not be shown twice once it commits while still running, got: {screen}"
    );
}

#[test]
fn tool_done_before_the_call_record_is_kept() {
    let chat = ChatId::from("c-early-done");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-early-done", ChatState::Tool)),
        },
    });
    harness.push(tool_done(&chat, &call, ToolStatus::Ok, 1500));

    let mut snapshot = empty_snapshot(chat_summary("c-early-done", ChatState::Tool));
    snapshot
        .records
        .push(call_record(1, 0, read_file_call(call, "lib.rs")));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });

    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("Reading lib.rs"))
        .expect("the call line is shown");
    assert!(
        row.contains("✅"),
        "expected the ToolDone seen before the call's own record to still mark it done, got: {row}"
    );
}

#[test]
fn a_parallel_call_is_marked_before_the_others_finish() {
    let chat = ChatId::from("c-parallel");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call_a = CallId::new();
    let call_b = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-parallel", ChatState::Tool));
    snapshot
        .records
        .push(call_record(1, 0, read_file_call(call_a.clone(), "a.rs")));
    snapshot
        .records
        .push(call_record(2, 0, read_file_call(call_b.clone(), "b.rs")));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(running(&chat, &call_a, "gakode__read_file", "Reading a.rs"));
    harness.push(running(&chat, &call_b, "gakode__read_file", "Reading b.rs"));
    harness.push(tool_done(&chat, &call_a, ToolStatus::Ok, 10));

    let screen = harness.screen().join("\n");
    let row_a = screen.lines().find(|l| l.contains("Reading a.rs")).unwrap();
    let row_b = screen.lines().find(|l| l.contains("Reading b.rs")).unwrap();
    assert!(row_a.contains("✅"), "got: {row_a}");
    assert!(row_b.contains("⏳"), "got: {row_b}");
}

#[test]
fn running_calls_are_forgotten_when_the_turn_finishes() {
    let chat = ChatId::from("c-turn-done");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let turn = TurnId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-turn-done", ChatState::Tool));
    snapshot.records.push(LogRecord {
        v: 1,
        seq: 1,
        at: 0,
        body: LogBody::Message {
            turn: turn.clone(),
            message: Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall {
                    call: read_file_call(call.clone(), "a.rs"),
                }],
            },
        },
    });
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(running(&chat, &call, "gakode__read_file", "Reading a.rs"));
    let screen = harness.screen().join("\n");
    assert!(
        screen
            .lines()
            .find(|l| l.contains("Reading a.rs"))
            .unwrap()
            .contains("⏳")
    );

    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: LogRecord {
                v: 1,
                seq: 2,
                at: 1,
                body: LogBody::TurnFinished {
                    turn,
                    outcome: FinishKind::Interrupted,
                    error: None,
                },
            },
        },
    });
    let screen = harness.screen().join("\n");
    let row = screen.lines().find(|l| l.contains("Reading a.rs")).unwrap();
    assert!(
        !row.contains("⏳"),
        "the call must stop being shown as running once its turn finished, got: {row}"
    );
    assert!(row.contains("❌"), "got: {row}");
}

#[test]
fn a_running_task_call_is_hidden_from_the_transcript_but_still_drives_the_footer() {
    let chat = ChatId::from("c-task");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-task", ChatState::Tool)),
        },
    });
    let call = CallId::new();
    harness.push(running(
        &chat,
        &call,
        "gakode__task",
        "Delegating to explorer",
    ));

    let screen = harness.screen().join("\n");
    assert_eq!(
        screen.matches("Delegating to explorer").count(),
        1,
        "a running task call must not add its own live line to the transcript (only the \
         footer's progress text should show its label), got: {screen}"
    );
}

#[test]
fn elapsed_survives_a_reset() {
    let chat = ChatId::from("c-elapsed");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let snapshot_with_call = || {
        let mut snapshot = empty_snapshot(chat_summary("c-elapsed", ChatState::Tool));
        snapshot
            .records
            .push(call_record(1, 0, read_file_call(call.clone(), "a.rs")));
        snapshot
    };
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: snapshot_with_call(),
        },
    });
    harness.push(running(&chat, &call, "gakode__read_file", "Reading a.rs"));
    let screen = harness.screen().join("\n");
    let before = screen
        .lines()
        .find(|l| l.contains("Reading a.rs"))
        .unwrap()
        .to_string();
    assert!(before.contains("⏳"));
    assert!(
        before.contains("0s"),
        "expected an elapsed time, got: {before}"
    );

    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset {
            snapshot: snapshot_with_call(),
        },
    });
    let screen = harness.screen().join("\n");
    let after = screen.lines().find(|l| l.contains("Reading a.rs")).unwrap();
    assert!(after.contains("⏳"));
    assert!(
        after.contains("0s"),
        "expected the elapsed time to survive the reset, got: {after}"
    );
}

#[test]
fn a_preparing_line_shows_until_the_call_is_committed() {
    let chat = ChatId::from("c-preparing");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-preparing", ChatState::Tool)),
        },
    });
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolCallDelta {
                name: "gakode__read_file".into(),
                json: "{\"path\":".into(),
            },
        },
    });
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("Reading file"),
        "expected the generic preparing label while arguments stream, got: {screen}"
    );

    let call = CallId::new();
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Record {
            record: call_record(1, 0, read_file_call(call, "a.rs")),
        },
    });
    let screen = harness.screen().join("\n");
    assert!(!screen.contains("Reading file"));
    assert!(screen.contains("Reading a.rs"));
}

#[test]
fn a_preparing_line_is_replaced_by_its_running_line() {
    // Idle, for the same reason as `a_committed_running_call_is_shown_once`.
    let chat = ChatId::from("c-prep-run");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-prep-run", ChatState::Idle)),
        },
    });
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolCallDelta {
                name: "gakode__read_file".into(),
                json: String::new(),
            },
        },
    });
    assert_eq!(
        harness.screen().join("\n").matches("Reading file").count(),
        1
    );

    let call = CallId::new();
    harness.push(running(&chat, &call, "gakode__read_file", "Reading a.rs"));
    let screen = harness.screen().join("\n");
    assert!(!screen.contains("Reading file"));
    assert_eq!(screen.matches("Reading a.rs").count(), 1);
}

#[test]
fn a_restarted_step_clears_preparing_lines() {
    let chat = ChatId::from("c-step-reset");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-step-reset", ChatState::Tool)),
        },
    });
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ToolCallDelta {
                name: "gakode__read_file".into(),
                json: String::new(),
            },
        },
    });
    assert!(harness.screen().join("\n").contains("Reading file"));

    harness.push(Push::Chat {
        chat,
        item: ChatPush::Live {
            event: LiveEvent::StepReset,
        },
    });
    assert!(!harness.screen().join("\n").contains("Reading file"));
}

#[test]
fn tab_watches_and_unwatches_the_sub_agent() {
    let chat = ChatId::from("c-watch");
    let child = ChatId::from("c-watch-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-watch", ChatState::WaitingAgents));
    snapshot
        .records
        .push(call_record(1, 0, agent_call(call.clone())));
    snapshot
        .records
        .push(output_record(2, 0, call, agent_result(child.clone())));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });
    harness.requests(); // drain open()'s own ChatWatch for this chat

    harness.key("TAB");
    assert_eq!(watch_chats(harness.requests()), vec![child.clone()]);

    harness.key("TAB");
    assert_eq!(unwatch_chats(harness.requests()), vec![child]);
}

#[test]
fn child_text_deltas_do_not_rebuild_the_transcript() {
    let chat = ChatId::from("c-child-live");
    let child = ChatId::from("c-child-live-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-child-live", ChatState::WaitingAgents));
    snapshot
        .records
        .push(call_record(1, 0, agent_call(call.clone())));
    snapshot
        .records
        .push(output_record(2, 0, call, agent_result(child.clone())));
    harness.push(Push::Chat {
        chat,
        item: ChatPush::Reset { snapshot },
    });
    harness.key("TAB"); // opens and watches the child

    let before = harness.screen().join("\n");
    harness.push(Push::Chat {
        chat: child,
        item: ChatPush::Live {
            event: LiveEvent::TextDelta {
                text: "should not appear".into(),
            },
        },
    });
    let after = harness.screen().join("\n");
    assert!(!after.contains("should not appear"));
    assert_eq!(
        before, after,
        "a child's live text must not change the parent's transcript"
    );
}

#[test]
fn a_finished_sub_agent_can_still_be_opened_before_its_result_is_committed() {
    let chat = ChatId::from("c-early-open");
    let child = ChatId::from("c-early-open-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-early-open", ChatState::WaitingAgents));
    snapshot
        .records
        .push(call_record(1, 0, agent_call(call.clone())));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(agent_started(&chat, &call, &child));
    // The child already finished its own turn, but the parent has not committed the
    // `ToolOutput` yet (the window while `run_subagent` is still returning).
    harness.push(Push::Overview {
        overview: Overview {
            chats: vec![chat_summary("c-early-open-sub", ChatState::Idle)],
            ..Overview::default()
        },
    });
    harness.requests();

    harness.key("TAB");
    assert_eq!(watch_chats(harness.requests()), vec![child]);
}

#[test]
fn a_waiting_child_call_marks_its_agent() {
    let chat = ChatId::from("c-child-wait");
    let child = ChatId::from("c-child-wait-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-child-wait", ChatState::WaitingAgents));
    snapshot
        .records
        .push(call_record(1, 0, agent_call(call.clone())));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(agent_started(&chat, &call, &child));
    harness.overview(Overview {
        attention: vec![AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from("p-test"),
            chat: child,
            root_chat: chat.clone(),
            agent: "explorer".into(),
            call: CallId::new(),
            at: 1,
            body: AttentionBody::Approval {
                tool: "shell_command".into(),
                args: serde_json::json!({}),
                preview: None,
                reason: None,
            },
        }],
        ..Overview::default()
    });

    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("explorer"))
        .expect("sub-agent line shown");
    assert!(
        row.contains("🚧"),
        "expected a waiting call in the sub-agent to mark the parent's line, got: {row}"
    );
}

#[test]
fn a_sub_agent_header_shows_steps_context_and_time() {
    let chat = ChatId::from("c-header");
    let child = ChatId::from("c-header-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-header", ChatState::WaitingAgents));
    snapshot
        .records
        .push(call_record(1, 0, agent_call(call.clone())));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(agent_started(&chat, &call, &child));
    harness.push(agent_progress(&chat, &call, 3, Some(28_500), Some(200_000)));
    harness.push(running(
        &chat,
        &call,
        "gakode__spawn_agent",
        "explorer: look",
    ));

    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("explorer"))
        .expect("sub-agent line shown");
    let steps = format!(
        "(3 steps, {} / {})",
        format_tokens(28_500),
        format_tokens(200_000)
    );
    assert!(row.contains(&steps), "got: {row}");
    assert!(row.contains("⏳"), "got: {row}");
}

#[test]
fn unknown_progress_parts_are_left_out() {
    let chat = ChatId::from("c-unknown-progress");
    let child = ChatId::from("c-unknown-progress-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let mut snapshot = empty_snapshot(chat_summary("c-unknown-progress", ChatState::WaitingAgents));
    snapshot
        .records
        .push(call_record(1, 0, agent_call(call.clone())));
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset { snapshot },
    });
    harness.push(agent_started(&chat, &call, &child));
    harness.push(agent_progress(&chat, &call, 2, None, None));

    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("explorer"))
        .expect("sub-agent line shown");
    assert!(row.contains("(2 steps)"), "got: {row}");
    assert!(!row.contains('/'), "got: {row}");
}

#[test]
fn a_reopened_chat_keeps_the_finished_header() {
    let chat = ChatId::from("c-reopen");
    let child = ChatId::from("c-reopen-sub");
    let mut harness = Harness::new(Box::new(ChatView::new(chat.clone())), 80, 24);
    let call = CallId::new();
    let finished_snapshot = || {
        let mut snapshot = empty_snapshot(chat_summary("c-reopen", ChatState::Idle));
        snapshot
            .records
            .push(call_record(1, 0, agent_call(call.clone())));
        snapshot.records.push(output_record(
            2,
            0,
            call.clone(),
            agent_result(child.clone()),
        ));
        snapshot
    };
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: finished_snapshot(),
        },
    });
    harness.push(agent_started(&chat, &call, &child));
    harness.push(agent_progress(&chat, &call, 5, None, None));
    let screen = harness.screen().join("\n");
    let before = screen
        .lines()
        .find(|l| l.contains("explorer"))
        .expect("sub-agent line shown")
        .to_string();
    assert!(before.contains("(5 steps)"));
    assert!(before.contains("✅"));

    // A reconnect resends `Reset` and then re-primes the finished agent's progress, exactly
    // as `subscribe` does; the header must keep showing the same steps and mark.
    harness.push(Push::Chat {
        chat: chat.clone(),
        item: ChatPush::Reset {
            snapshot: finished_snapshot(),
        },
    });
    harness.push(agent_started(&chat, &call, &child));
    harness.push(agent_progress(&chat, &call, 5, None, None));
    let screen = harness.screen().join("\n");
    let after = screen
        .lines()
        .find(|l| l.contains("explorer"))
        .expect("sub-agent line shown");
    assert!(after.contains("(5 steps)"), "got: {after}");
    assert!(after.contains("✅"), "got: {after}");
}

#[test]
fn thought_time_is_shown_only_when_measured() {
    let measured_chat = ChatId::from("c-thought-measured");
    let mut harness = Harness::new(Box::new(ChatView::new(measured_chat.clone())), 80, 24);
    harness.push(Push::Chat {
        chat: measured_chat.clone(),
        item: ChatPush::Reset {
            snapshot: empty_snapshot(chat_summary("c-thought-measured", ChatState::Thinking)),
        },
    });
    harness.push(Push::Chat {
        chat: measured_chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::ReasoningDelta { text: "hm".into() },
        },
    });
    harness.screen(); // a render ticks the clock, starting the measurement
    harness.push(Push::Chat {
        chat: measured_chat.clone(),
        item: ChatPush::Live {
            event: LiveEvent::TextDelta { text: "ok".into() },
        },
    });
    let message = Message {
        role: Role::Assistant,
        parts: vec![
            Part::Reasoning {
                text: "hm".into(),
                opaque: None,
            },
            Part::Text { text: "ok".into() },
        ],
    };
    harness.push(Push::Chat {
        chat: measured_chat,
        item: ChatPush::Record {
            record: message_record(1, 0, message),
        },
    });
    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("Thought"))
        .expect("thought line shown");
    assert!(
        row.contains("0s"),
        "expected a measured thought to show its time, got: {row}"
    );

    let unmeasured_chat = ChatId::from("c-thought-unmeasured");
    let mut harness = Harness::new(Box::new(ChatView::new(unmeasured_chat.clone())), 80, 24);
    let message = Message {
        role: Role::Assistant,
        parts: vec![Part::Reasoning {
            text: "hm".into(),
            opaque: None,
        }],
    };
    let mut snapshot = empty_snapshot(chat_summary("c-thought-unmeasured", ChatState::Idle));
    snapshot.records.push(message_record(1, 0, message));
    harness.push(Push::Chat {
        chat: unmeasured_chat,
        item: ChatPush::Reset { snapshot },
    });
    let screen = harness.screen().join("\n");
    let row = screen
        .lines()
        .find(|l| l.contains("Thought"))
        .expect("thought line shown even without a measured time");
    assert!(
        row.trim_end().ends_with("Thought"),
        "expected no mark or time without a live measurement, got: {row}"
    );
}
