use std::collections::{BTreeMap, HashSet};

use gakode_contracts::{
    FinishKind, LogBody, LogRecord, Message, Part, Role, ToolCall, ToolContent, ToolDisplay,
    ToolResult, describe,
};
use gakode_core::{CallId, ChatId, sanitize};

use crate::markdown::flatten;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    User,
    Assistant,
    ToolFold,
    ToolBody,
    Notice,
    Divider,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TLine {
    pub text: String,
    pub call: Option<CallId>,
    pub path: Option<String>,
    /// Set when this fold line's call produced a `ToolDisplay::Agent { chat }` result, so the
    /// transcript can offer to open the sub-agent's chat.
    pub agent_chat: Option<ChatId>,
    pub message_start: bool,
    pub kind: LineKind,
}

pub struct Built {
    pub lines: Vec<TLine>,
    pub text: String,
}

pub fn build(
    records: &[LogRecord],
    live_text: &str,
    live_reasoning: &str,
    expanded: &HashSet<CallId>,
) -> Built {
    let mut results: BTreeMap<CallId, ToolResult> = BTreeMap::new();
    for record in records {
        if let LogBody::Message { message, .. } = &record.body {
            for part in &message.parts {
                if let Part::ToolOutput {
                    call_id, result, ..
                } = part
                {
                    results.insert(call_id.clone(), result.clone());
                }
            }
        }
    }

    let mut lines = Vec::new();
    for record in records {
        match &record.body {
            LogBody::Message { message, .. } => {
                push_message(&mut lines, message, &results, expanded)
            }
            LogBody::Notice { text } => {
                push_plain(&mut lines, sanitize(text).into_owned(), LineKind::Notice)
            }
            LogBody::Compaction { summary } => {
                push_plain(
                    &mut lines,
                    format!("--- compacted: {} ---", sanitize(summary)),
                    LineKind::Divider,
                );
            }
            LogBody::TurnFinished { outcome, error, .. } => {
                let text = match error {
                    Some(message) => {
                        Some(format!("turn {outcome:?} failed: {}", sanitize(message)))
                    }
                    None => match outcome {
                        FinishKind::Completed => None,
                        FinishKind::Cancelled => Some("turn cancelled".to_string()),
                        FinishKind::Interrupted => Some("turn interrupted".to_string()),
                        FinishKind::Failed => Some("turn failed".to_string()),
                    },
                };
                if let Some(text) = text {
                    push_plain(&mut lines, text, LineKind::Notice);
                }
            }
            _ => {}
        }
    }
    if !live_reasoning.is_empty() {
        push_plain(
            &mut lines,
            format!("… {}", sanitize(live_reasoning)),
            LineKind::Assistant,
        );
    }
    for line in flatten(live_text).lines() {
        push_plain(&mut lines, line.to_string(), LineKind::Assistant);
    }

    let text = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Built { lines, text }
}

fn push_message(
    lines: &mut Vec<TLine>,
    message: &Message,
    results: &BTreeMap<CallId, ToolResult>,
    expanded: &HashSet<CallId>,
) {
    let mut first = true;
    for part in &message.parts {
        match part {
            Part::Text { text } => {
                let kind = if message.role == Role::User {
                    LineKind::User
                } else {
                    LineKind::Assistant
                };
                let prefix = if message.role == Role::User { "> " } else { "" };
                for line in flatten(text).lines() {
                    push_line(lines, format!("{prefix}{line}"), None, None, first, kind);
                    first = false;
                }
            }
            Part::Reasoning { text, .. } => {
                for line in flatten(text).lines() {
                    push_line(
                        lines,
                        format!("… {line}"),
                        None,
                        None,
                        first,
                        LineKind::Assistant,
                    );
                    first = false;
                }
            }
            Part::Image { .. } => {
                push_line(
                    lines,
                    "[image]".into(),
                    None,
                    None,
                    first,
                    LineKind::Assistant,
                );
                first = false;
            }
            Part::ToolCall { call } => {
                push_tool(
                    lines,
                    call,
                    results.get(&call.id),
                    expanded.contains(&call.id),
                    first,
                );
                first = false;
            }
            Part::ToolOutput { .. } => {}
        }
    }
}

fn tool_path(call: &ToolCall, result: Option<&ToolResult>) -> Option<String> {
    if let Some(ToolResult {
        display: Some(ToolDisplay::Diff { path, .. }),
        ..
    }) = result
    {
        return Some(path.clone());
    }
    call.args
        .get("path")
        .and_then(|v| v.as_str())
        .map(String::from)
}

fn tool_agent_chat(result: Option<&ToolResult>) -> Option<ChatId> {
    match result {
        Some(ToolResult {
            display: Some(ToolDisplay::Agent { chat }),
            ..
        }) => Some(chat.clone()),
        _ => None,
    }
}

fn push_tool(
    lines: &mut Vec<TLine>,
    call: &ToolCall,
    result: Option<&ToolResult>,
    expanded: bool,
    message_start: bool,
) {
    let path = tool_path(call, result);
    let arrow = if expanded { "▼" } else { "▶" };
    push_line(
        lines,
        format!("{arrow} {}", describe(call)),
        Some(call.id.clone()),
        path.clone(),
        message_start,
        LineKind::ToolFold,
    );
    if let Some(chat) = tool_agent_chat(result)
        && let Some(last) = lines.last_mut()
    {
        last.agent_chat = Some(chat);
    }
    if !expanded {
        return;
    }
    push_line(
        lines,
        format!("  args: {}", sanitize(&call.args.to_string())),
        Some(call.id.clone()),
        path.clone(),
        false,
        LineKind::ToolBody,
    );
    match result {
        None => push_line(
            lines,
            "  (running)".into(),
            Some(call.id.clone()),
            path,
            false,
            LineKind::ToolBody,
        ),
        Some(result) => {
            push_line(
                lines,
                format!("  status: {:?}", result.status),
                Some(call.id.clone()),
                path.clone(),
                false,
                LineKind::ToolBody,
            );
            for content in &result.content {
                match content {
                    ToolContent::Text { text } => {
                        for line in sanitize(text).lines() {
                            push_line(
                                lines,
                                format!("  {line}"),
                                Some(call.id.clone()),
                                path.clone(),
                                false,
                                LineKind::ToolBody,
                            );
                        }
                    }
                    ToolContent::Image { .. } => {
                        push_line(
                            lines,
                            "  [image]".into(),
                            Some(call.id.clone()),
                            path.clone(),
                            false,
                            LineKind::ToolBody,
                        );
                    }
                }
            }
            if let Some(ToolDisplay::Diff {
                path: diff_path,
                unified,
            }) = &result.display
            {
                push_line(
                    lines,
                    format!("  diff: {}", sanitize(diff_path)),
                    Some(call.id.clone()),
                    path.clone(),
                    false,
                    LineKind::ToolBody,
                );
                for line in diff_lines(unified) {
                    push_line(
                        lines,
                        format!("  {line}"),
                        Some(call.id.clone()),
                        path.clone(),
                        false,
                        LineKind::ToolBody,
                    );
                }
            }
        }
    }
}

fn push_plain(lines: &mut Vec<TLine>, text: String, kind: LineKind) {
    push_line(lines, text, None, None, true, kind);
}

fn push_line(
    lines: &mut Vec<TLine>,
    text: String,
    call: Option<CallId>,
    path: Option<String>,
    message_start: bool,
    kind: LineKind,
) {
    lines.push(TLine {
        text,
        call,
        path,
        agent_chat: None,
        message_start,
        kind,
    });
}

pub fn diff_lines(unified: &str) -> Vec<String> {
    sanitize(unified).lines().map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(body: LogBody) -> LogRecord {
        LogRecord {
            v: 1,
            seq: 0,
            at: 0,
            body,
        }
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::Text { text: text.into() }],
        }
    }

    #[test]
    fn live_text_shows_while_streaming_then_disappears_once_committed() {
        let expanded = HashSet::new();
        let streaming = build(&[], "partial reply", "", &expanded);
        assert!(streaming.text.contains("partial reply"));

        let assistant = Message {
            role: Role::Assistant,
            parts: vec![Part::Text {
                text: "final reply".into(),
            }],
        };
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: assistant,
        })];
        let committed = build(&records, "", "", &expanded);
        assert!(committed.text.contains("final reply"));
        assert!(!committed.text.contains("partial reply"));
    }

    #[test]
    fn tool_calls_fold_by_default() {
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.rs"}),
        };
        let assistant = Message {
            role: Role::Assistant,
            parts: vec![Part::ToolCall { call: call.clone() }],
        };
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: assistant,
        })];

        let folded = build(&records, "", "", &HashSet::new());
        assert!(folded.text.contains("▶ "));
        assert!(!folded.text.contains("args:"));

        let mut expanded = HashSet::new();
        expanded.insert(call.id.clone());
        let unfolded = build(&records, "", "", &expanded);
        assert!(unfolded.text.contains("▼ "));
        assert!(unfolded.text.contains("args:"));
    }

    #[test]
    fn control_characters_are_not_drawn() {
        let assistant = user("hi\u{1b}[31mthere");
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: assistant,
        })];
        let built = build(&records, "", "", &HashSet::new());
        assert!(!built.text.chars().any(|c| c.is_control() && c != '\n'));
    }
}
