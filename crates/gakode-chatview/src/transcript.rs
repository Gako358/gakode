use std::collections::{BTreeMap, HashSet};

use gakode_contracts::{
    FinishKind, LogBody, LogRecord, Message, Part, Role, ToolCall, ToolContent, ToolDisplay,
    ToolResult, ToolStatus, describe,
};
use gakode_core::{CallId, ChatId, sanitize};
use gakode_highlight::unified_rows;
use serde_json::Value;

use crate::markdown::{Paint, flatten, flatten_lines, shift_paint};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    UserHeader,
    User,
    Assistant,
    ToolFold,
    ToolBody,
    Notice,
    Divider,
}

/// Identifies the record that actually holds image bytes: `part` indexes `message.parts` of
/// the record at `seq`, and `content` additionally indexes `ToolResult::content` when that
/// part is a `Part::ToolOutput` rather than a direct `Part::Image`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct ImageKey {
    pub seq: u64,
    pub part: usize,
    pub content: Option<usize>,
}

/// A part of the transcript that `TAB` opens and closes.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum FoldId {
    Call(CallId),
    Thought { seq: u64, part: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TLine {
    pub text: String,
    pub fold: Option<FoldId>,
    pub path: Option<String>,
    /// Set when this fold line's call produced a `ToolDisplay::Agent { chat }` result, so the
    /// transcript can offer to open the sub-agent's chat.
    pub agent_chat: Option<ChatId>,
    pub message_start: bool,
    pub kind: LineKind,
    /// Row within the image block: 0 is the `[image]` caption, 1..=6 are the reserved rows
    /// painted in place over the original text.
    pub(crate) image: Option<(ImageKey, u8)>,
    pub(crate) paint: Paint,
}

pub struct Built {
    pub lines: Vec<TLine>,
    pub text: String,
}

pub fn build(
    records: &[LogRecord],
    live_text: &str,
    live_reasoning: &str,
    expanded: &HashSet<FoldId>,
) -> Built {
    let mut lines = committed_lines(records, expanded);
    push_live_lines(&mut lines, live_text, live_reasoning);
    let text = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Built { lines, text }
}

/// Call -> (seq, part, &ToolResult) of its output, captured directly while scanning once.
/// A later seq-based re-lookup would pick the wrong record when two records share a `seq`,
/// and would also make every rebuild quadratic.
fn tool_outputs(records: &[LogRecord]) -> BTreeMap<CallId, (u64, usize, &ToolResult)> {
    let mut outputs = BTreeMap::new();
    for record in records {
        if let LogBody::Message { message, .. } = &record.body {
            for (index, part) in message.parts.iter().enumerate() {
                if let Part::ToolOutput {
                    call_id, result, ..
                } = part
                {
                    outputs.insert(call_id.clone(), (record.seq, index, result));
                }
            }
        }
    }
    outputs
}

pub(crate) fn image_at(records: &[LogRecord], key: ImageKey) -> Option<(&str, &str)> {
    let record = records.iter().find(|record| record.seq == key.seq)?;
    let LogBody::Message { message, .. } = &record.body else {
        return None;
    };
    match (message.parts.get(key.part)?, key.content) {
        (Part::Image { media_type, data }, None) => Some((media_type.as_str(), data.as_str())),
        (Part::ToolOutput { result, .. }, Some(index)) => match result.content.get(index)? {
            ToolContent::Image { media_type, data } => Some((media_type.as_str(), data.as_str())),
            _ => None,
        },
        _ => None,
    }
}

#[derive(PartialEq)]
enum Block {
    User,
    Answer,
    Actions,
    Notice,
}

fn block_of(kind: LineKind) -> Block {
    match kind {
        LineKind::UserHeader | LineKind::User => Block::User,
        LineKind::Assistant => Block::Answer,
        LineKind::ToolFold | LineKind::ToolBody => Block::Actions,
        LineKind::Notice | LineKind::Divider => Block::Notice,
    }
}

/// Separates what comes next from the line above it; actions stack, and so do notices.
fn push_gap(lines: &mut Vec<TLine>, next: LineKind) {
    let Some(last) = lines.last() else {
        return;
    };
    let next = block_of(next);
    let stacks = matches!(next, Block::Actions | Block::Notice) && block_of(last.kind) == next;
    let blank = last.text.is_empty() && last.image.is_none();
    if !stacks && !blank {
        push_line(
            lines,
            String::new(),
            None,
            None,
            false,
            LineKind::Assistant,
            Paint::Plain,
        );
    }
}

fn committed_lines(records: &[LogRecord], expanded: &HashSet<FoldId>) -> Vec<TLine> {
    let outputs = tool_outputs(records);

    let mut lines = Vec::new();
    for record in records {
        match &record.body {
            LogBody::Message { message, .. } => {
                push_message(&mut lines, record.seq, message, &outputs, expanded)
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

    lines
}

fn push_live_lines(lines: &mut Vec<TLine>, live_text: &str, live_reasoning: &str) {
    if !live_reasoning.is_empty() {
        push_plain(
            lines,
            format!("… {}", sanitize(live_reasoning)),
            LineKind::ToolBody,
        );
    }
    let flat_lines = flatten_lines(live_text);
    if !flat_lines.is_empty() {
        push_gap(lines, LineKind::Assistant);
    }
    for flat in flat_lines {
        push_line(
            lines,
            flat.text,
            None,
            None,
            true,
            LineKind::Assistant,
            flat.paint,
        );
    }
}

pub(crate) fn append_live_lines(
    lines: &mut Vec<TLine>,
    text: &mut String,
    live_text: &str,
    live_reasoning: &str,
) {
    let start = lines.len();
    push_live_lines(lines, live_text, live_reasoning);
    append_text(lines, text, start);
}

fn append_text(lines: &[TLine], text: &mut String, start: usize) {
    for (index, line) in lines.iter().enumerate().skip(start) {
        if index != 0 {
            text.push('\n');
        }
        text.push_str(&line.text);
    }
}

pub(crate) fn append_running_line(
    lines: &mut Vec<TLine>,
    text: &mut String,
    call: &CallId,
    line: String,
) {
    let start = lines.len();
    push_gap(lines, LineKind::ToolFold);
    push_line(
        lines,
        line,
        Some(FoldId::Call(call.clone())),
        None,
        true,
        LineKind::ToolFold,
        Paint::Plain,
    );
    append_text(lines, text, start);
}

fn push_message(
    lines: &mut Vec<TLine>,
    record_seq: u64,
    message: &Message,
    outputs: &BTreeMap<CallId, (u64, usize, &ToolResult)>,
    expanded: &HashSet<FoldId>,
) {
    let mut first = true;
    if message.role == Role::User
        && message.parts.iter().any(|part| match part {
            Part::Text { text } => !text.trim().is_empty(),
            Part::Image { .. } => true,
            _ => false,
        })
    {
        push_gap(lines, LineKind::UserHeader);
        push_line(
            lines,
            "You".to_string(),
            None,
            None,
            first,
            LineKind::UserHeader,
            Paint::Plain,
        );
        first = false;
    }
    for (part_index, part) in message.parts.iter().enumerate() {
        match part {
            Part::Text { text } => {
                let kind = if message.role == Role::User {
                    LineKind::User
                } else {
                    LineKind::Assistant
                };
                let (prefix, shift) = if message.role == Role::User {
                    ("> ", 2)
                } else {
                    ("", 0)
                };
                let flat_lines = flatten_lines(text);
                if kind == LineKind::Assistant && !flat_lines.is_empty() {
                    push_gap(lines, kind);
                }
                for flat in flat_lines {
                    let paint = shift_paint(flat.paint, shift);
                    push_line(
                        lines,
                        format!("{prefix}{}", flat.text),
                        None,
                        None,
                        first,
                        kind,
                        paint,
                    );
                    first = false;
                }
            }
            Part::Reasoning { text, .. } => {
                let text = flatten(text);
                if text.trim().is_empty() {
                    continue;
                }
                let fold = FoldId::Thought {
                    seq: record_seq,
                    part: part_index,
                };
                let open = expanded.contains(&fold);
                push_gap(lines, LineKind::ToolFold);
                push_line(
                    lines,
                    format!("{} Thought", fold_arrow(open)),
                    Some(fold.clone()),
                    None,
                    first,
                    LineKind::ToolFold,
                    Paint::Plain,
                );
                first = false;
                if open {
                    for line in text.lines() {
                        push_line(
                            lines,
                            format!("  {line}"),
                            Some(fold.clone()),
                            None,
                            false,
                            LineKind::ToolBody,
                            Paint::Plain,
                        );
                    }
                }
            }
            Part::Image { .. } => {
                let kind = if message.role == Role::User {
                    LineKind::User
                } else {
                    LineKind::Assistant
                };
                let key = ImageKey {
                    seq: record_seq,
                    part: part_index,
                    content: None,
                };
                if kind == LineKind::Assistant {
                    push_gap(lines, kind);
                }
                push_image_lines(lines, key, None, None, first, kind, "[image]");
                first = false;
            }
            Part::ToolCall { call } => {
                let output = outputs.get(&call.id);
                let output_loc = output.map(|&(seq, part, _)| (seq, part));
                let result = output.map(|&(_, _, result)| result);
                push_gap(lines, LineKind::ToolFold);
                push_tool(
                    lines,
                    call,
                    result,
                    output_loc,
                    expanded.contains(&FoldId::Call(call.id.clone())),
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

fn fold_arrow(open: bool) -> &'static str {
    if open { "▼" } else { "▶" }
}

/// One line however long the call is; the whole of it is in the opened fold.
fn fold_header(call: &ToolCall, result: Option<&ToolResult>, open: bool) -> String {
    let description = describe(call);
    let description = sanitize(&description);
    let mut lines = description.lines();
    let first = lines.next().unwrap_or_default();
    let more = if lines.next().is_some() { " …" } else { "" };
    let failed = if result.is_some_and(|r| r.status != ToolStatus::Ok) {
        "✕ "
    } else {
        ""
    };
    format!("{} {failed}{first}{more}", fold_arrow(open))
}

fn arg_lines(args: &Value) -> Vec<String> {
    let Some(args) = args.as_object().filter(|args| !args.is_empty()) else {
        return vec![format!("  args: {}", sanitize(&args.to_string()))];
    };
    let mut lines = vec!["  args:".to_string()];
    for (key, value) in args {
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        let (key, value) = (sanitize(key), sanitize(&value));
        if value.contains('\n') {
            lines.push(format!("    {key}:"));
            lines.extend(value.lines().map(|line| format!("      {line}")));
        } else {
            lines.push(format!("    {key}: {value}"));
        }
    }
    lines
}

fn push_tool(
    lines: &mut Vec<TLine>,
    call: &ToolCall,
    result: Option<&ToolResult>,
    output_loc: Option<(u64, usize)>,
    expanded: bool,
    message_start: bool,
) {
    let path = tool_path(call, result);
    let fold = FoldId::Call(call.id.clone());
    push_line(
        lines,
        fold_header(call, result, expanded),
        Some(fold.clone()),
        path.clone(),
        message_start,
        LineKind::ToolFold,
        Paint::Plain,
    );
    if let Some(chat) = tool_agent_chat(result)
        && let Some(last) = lines.last_mut()
    {
        last.agent_chat = Some(chat);
    }
    if !expanded {
        return;
    }
    for line in arg_lines(&call.args) {
        push_line(
            lines,
            line,
            Some(fold.clone()),
            path.clone(),
            false,
            LineKind::ToolBody,
            Paint::Plain,
        );
    }
    match result {
        None => push_line(
            lines,
            "  (running)".into(),
            Some(fold.clone()),
            path,
            false,
            LineKind::ToolBody,
            Paint::Plain,
        ),
        Some(result) => {
            push_line(
                lines,
                format!("  status: {:?}", result.status),
                Some(fold.clone()),
                path.clone(),
                false,
                LineKind::ToolBody,
                Paint::Plain,
            );
            for (content_index, content) in result.content.iter().enumerate() {
                match content {
                    ToolContent::Text { text } => {
                        for line in sanitize(text).lines() {
                            push_line(
                                lines,
                                format!("  {line}"),
                                Some(fold.clone()),
                                path.clone(),
                                false,
                                LineKind::ToolBody,
                                Paint::Plain,
                            );
                        }
                    }
                    ToolContent::Image { .. } => {
                        if let Some((seq, part)) = output_loc {
                            let key = ImageKey {
                                seq,
                                part,
                                content: Some(content_index),
                            };
                            push_image_lines(
                                lines,
                                key,
                                Some(fold.clone()),
                                path.clone(),
                                false,
                                LineKind::ToolBody,
                                "  [image]",
                            );
                        }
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
                    Some(fold.clone()),
                    path.clone(),
                    false,
                    LineKind::ToolBody,
                    Paint::Plain,
                );
                let diff = diff_lines(unified);
                let rows = unified_rows(diff_path, &diff);
                for (line, row) in diff.into_iter().zip(rows) {
                    push_line(
                        lines,
                        format!("  {line}"),
                        Some(fold.clone()),
                        path.clone(),
                        false,
                        LineKind::ToolBody,
                        Paint::Diff(row),
                    );
                }
            }
        }
    }
}

fn push_plain(lines: &mut Vec<TLine>, text: String, kind: LineKind) {
    push_gap(lines, kind);
    push_line(lines, text, None, None, true, kind, Paint::Plain);
}

fn push_line(
    lines: &mut Vec<TLine>,
    text: String,
    fold: Option<FoldId>,
    path: Option<String>,
    message_start: bool,
    kind: LineKind,
    paint: Paint,
) {
    lines.push(TLine {
        text,
        fold,
        path,
        agent_chat: None,
        message_start,
        kind,
        image: None,
        paint,
    });
}

/// Rows 1..=6 are reserved for painting and stay empty, so no base64 reaches searchable text.
const IMAGE_ROWS: u8 = 6;

fn push_image_lines(
    lines: &mut Vec<TLine>,
    key: ImageKey,
    fold: Option<FoldId>,
    path: Option<String>,
    message_start: bool,
    kind: LineKind,
    caption: &str,
) {
    lines.push(TLine {
        text: caption.to_string(),
        fold: fold.clone(),
        path: path.clone(),
        agent_chat: None,
        message_start,
        kind,
        image: Some((key, 0)),
        paint: Paint::Plain,
    });
    for row in 1..=IMAGE_ROWS {
        lines.push(TLine {
            text: String::new(),
            fold: fold.clone(),
            path: path.clone(),
            agent_chat: None,
            message_start: false,
            kind,
            image: Some((key, row)),
            paint: Paint::Plain,
        });
    }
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

    fn record_at(seq: u64, body: LogBody) -> LogRecord {
        LogRecord {
            v: 1,
            seq,
            at: 0,
            body,
        }
    }

    fn message_record(seq: u64, message: Message) -> LogRecord {
        record_at(
            seq,
            LogBody::Message {
                turn: gakode_core::TurnId::new(),
                message,
            },
        )
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::Text { text: text.into() }],
        }
    }

    fn image_result(images: Vec<(&str, &str)>, text: Option<&str>) -> ToolResult {
        let mut content = Vec::new();
        if let Some(text) = text {
            content.push(ToolContent::Text { text: text.into() });
        }
        for (media_type, data) in images {
            content.push(ToolContent::Image {
                media_type: media_type.into(),
                data: data.into(),
            });
        }
        ToolResult {
            status: ToolStatus::Ok,
            content,
            display: None,
        }
    }

    /// Builds a `ToolCall` record (at `seq_call`) and its `ToolOutput` record (at
    /// `seq_output`) sharing one call id, mirroring how the real log splits a call from the
    /// separately persisted result message.
    fn tool_pair(
        seq_call: u64,
        seq_output: u64,
        path: &str,
        result: ToolResult,
    ) -> (CallId, LogRecord, LogRecord) {
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "view_image".into(),
            args: serde_json::json!({ "path": path }),
        };
        let assistant = message_record(
            seq_call,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let output = message_record(
            seq_output,
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: "1".into(),
                    result,
                }],
            },
        );
        (call.id, assistant, output)
    }

    fn assistant(parts: Vec<Part>) -> LogRecord {
        message_record(
            9,
            Message {
                role: Role::Assistant,
                parts,
            },
        )
    }

    fn text_part(text: &str) -> Part {
        Part::Text { text: text.into() }
    }

    fn shell_call(command: &str) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "shell_command".into(),
            args: serde_json::json!({ "command": command, "timeout": 5 }),
        }
    }

    #[test]
    fn prompts_get_a_header_and_actions_stack_between_answers() {
        let records = vec![
            message_record(1, user("fix it")),
            assistant(vec![
                Part::Reasoning {
                    text: "secret plan".into(),
                    opaque: None,
                },
                text_part("looking"),
                Part::ToolCall {
                    call: shell_call("ls"),
                },
                Part::ToolCall {
                    call: shell_call("pwd"),
                },
                text_part("done"),
            ]),
        ];
        let built = build(&records, "", "", &HashSet::new());
        assert_eq!(
            built.text,
            "You\n> fix it\n\n▶ Thought\n\nlooking\n\n\
             ▶ shell_command ls\n▶ shell_command pwd\n\ndone"
        );
    }

    #[test]
    fn a_tool_result_message_gets_no_prompt_header() {
        let (_, call, output) = tool_pair(1, 2, "a.png", image_result(Vec::new(), None));
        let built = build(&[call, output], "", "", &HashSet::new());
        assert_eq!(built.text, "▶ view_image a.png");
    }

    #[test]
    fn a_thought_opens_on_its_own() {
        let records = vec![assistant(vec![Part::Reasoning {
            text: "secret plan".into(),
            opaque: None,
        }])];
        let expanded = HashSet::from([FoldId::Thought { seq: 9, part: 0 }]);
        let built = build(&records, "", "", &expanded);
        assert_eq!(built.text, "▼ Thought\n  secret plan");
    }

    #[test]
    fn a_multi_line_command_keeps_a_one_line_header_and_opens_readably() {
        let call = shell_call("cat <<E\nhi\nE");
        let id = FoldId::Call(call.id.clone());
        let records = vec![assistant(vec![Part::ToolCall { call }])];
        let folded = build(&records, "", "", &HashSet::new());
        assert_eq!(folded.text, "▶ shell_command cat <<E …");

        let opened = build(&records, "", "", &HashSet::from([id]));
        assert!(
            opened.text.contains(
                "  args:\n    command:\n      cat <<E\n      hi\n      E\n    timeout: 5"
            ),
            "got: {}",
            opened.text
        );
    }

    #[test]
    fn a_failed_call_is_marked_while_folded() {
        let mut result = image_result(Vec::new(), Some("no such file"));
        result.status = ToolStatus::Error;
        let (_, call, output) = tool_pair(1, 2, "a.png", result);
        let built = build(&[call, output], "", "", &HashSet::new());
        assert_eq!(built.text, "▶ ✕ view_image a.png");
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
        expanded.insert(FoldId::Call(call.id.clone()));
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

    #[test]
    fn full_build_matches_committed_plus_live_suffix() {
        let assistant = Message {
            role: Role::Assistant,
            parts: vec![
                Part::Reasoning {
                    text: "thinking".into(),
                    opaque: None,
                },
                Part::Text {
                    text: "ready".into(),
                },
            ],
        };
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: assistant,
        })];
        let mut split = build(&records, "", "", &HashSet::new());
        append_live_lines(&mut split.lines, &mut split.text, "delta", "live\u{1f60a}");

        let full = build(&records, "delta", "live\u{1f60a}", &HashSet::new());
        assert_eq!(split.lines, full.lines);
        assert_eq!(split.text, full.text);
    }

    #[test]
    fn image_at_distinguishes_two_content_indices() {
        let (_call, _assistant, output) = tool_pair(
            1,
            2,
            "shot.png",
            image_result(vec![("image/png", "AAA"), ("image/jpeg", "BBB")], None),
        );
        let records = vec![output];

        assert_eq!(
            image_at(
                &records,
                ImageKey {
                    seq: 2,
                    part: 0,
                    content: Some(0)
                }
            ),
            Some(("image/png", "AAA"))
        );
        assert_eq!(
            image_at(
                &records,
                ImageKey {
                    seq: 2,
                    part: 0,
                    content: Some(1)
                }
            ),
            Some(("image/jpeg", "BBB"))
        );
    }

    #[test]
    fn folded_and_expanded_mixed_text_and_tool_images() {
        let (call_id, assistant, output) = tool_pair(
            1,
            2,
            "shot.png",
            image_result(vec![("image/png", "AAA")], Some("caption text")),
        );
        let records = vec![assistant, output];

        let folded = build(&records, "", "", &HashSet::new());
        assert!(!folded.text.contains("[image]"));
        assert!(folded.lines.iter().all(|line| line.image.is_none()));

        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call_id));
        let opened = build(&records, "", "", &expanded);
        assert!(opened.text.contains("caption text"));

        let image_lines: Vec<&TLine> = opened
            .lines
            .iter()
            .filter(|line| line.image.is_some())
            .collect();
        assert_eq!(image_lines.len(), 7);
        let key = image_lines[0].image.unwrap().0;
        assert_eq!(
            key,
            ImageKey {
                seq: 2,
                part: 0,
                content: Some(1)
            }
        );
        assert!(image_lines.iter().all(|line| line.image.unwrap().0 == key));
        let rows: Vec<u8> = image_lines
            .iter()
            .map(|line| line.image.unwrap().1)
            .collect();
        assert_eq!(rows, vec![0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(image_lines[0].text, "  [image]");
        assert!(image_lines[1..].iter().all(|line| line.text.is_empty()));
    }

    #[test]
    fn missing_call_then_history_prepend() {
        let (call_id, assistant, output) = tool_pair(
            1,
            5,
            "shot.png",
            image_result(vec![("image/png", "AAA")], None),
        );
        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call_id));

        let only_output = vec![output.clone()];
        let before = build(&only_output, "", "", &expanded);
        assert!(before.lines.iter().all(|line| line.image.is_none()));
        assert!(!before.text.contains("[image]"));

        let prepended = vec![assistant, output];
        let after = build(&prepended, "", "", &expanded);
        let image_line = after
            .lines
            .iter()
            .find(|line| line.image.is_some())
            .expect("image appears once the call is loaded");
        assert_eq!(
            image_line.image.unwrap().0,
            ImageKey {
                seq: 5,
                part: 0,
                content: Some(0)
            }
        );
    }

    #[test]
    fn duplicate_titles_keep_distinct_keys() {
        let (call_a, assistant_a, output_a) = tool_pair(
            1,
            2,
            "shot.png",
            image_result(vec![("image/png", "AAA")], None),
        );
        let (call_b, assistant_b, output_b) = tool_pair(
            3,
            4,
            "shot.png",
            image_result(vec![("image/png", "BBB")], None),
        );
        let records = vec![assistant_a, output_a, assistant_b, output_b];

        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call_a));
        expanded.insert(FoldId::Call(call_b));

        let built = build(&records, "", "", &expanded);
        assert_eq!(built.text.matches("view_image shot.png").count(), 2);

        let mut keys: Vec<ImageKey> = built
            .lines
            .iter()
            .filter_map(|line| line.image.map(|(key, _)| key))
            .collect();
        keys.dedup();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        assert_eq!(image_at(&records, keys[0]), Some(("image/png", "AAA")));
        assert_eq!(image_at(&records, keys[1]), Some(("image/png", "BBB")));
    }

    #[test]
    fn no_payload_in_joined_text() {
        let payload = "ZmFrZS1pbWFnZS1wYXlsb2FkLWRhdGE".to_string();
        let assistant = Message {
            role: Role::Assistant,
            parts: vec![Part::Image {
                media_type: "image/png".into(),
                data: payload.clone(),
            }],
        };
        let records = vec![message_record(1, assistant)];
        let built = build(&records, "", "", &HashSet::new());
        assert!(!built.text.contains(&payload));
        assert!(built.text.contains("[image]"));
    }

    #[test]
    fn user_and_assistant_images_get_matching_kind() {
        let user_message = Message {
            role: Role::User,
            parts: vec![Part::Image {
                media_type: "image/png".into(),
                data: "AAA".into(),
            }],
        };
        let assistant_message = Message {
            role: Role::Assistant,
            parts: vec![Part::Image {
                media_type: "image/png".into(),
                data: "BBB".into(),
            }],
        };
        let records = vec![
            message_record(1, user_message),
            message_record(2, assistant_message),
        ];
        let built = build(&records, "", "", &HashSet::new());
        let captions: Vec<&TLine> = built
            .lines
            .iter()
            .filter(|line| line.text == "[image]")
            .collect();
        assert_eq!(captions.len(), 2);
        assert_eq!(captions[0].kind, LineKind::User);
        assert_eq!(captions[1].kind, LineKind::Assistant);
    }

    #[test]
    fn unchanged_ordinary_lines_have_no_image() {
        let assistant = user("hello");
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: assistant,
        })];
        let built = build(&records, "", "", &HashSet::new());
        assert!(built.lines.iter().all(|line| line.image.is_none()));
    }

    #[test]
    fn live_deltas_do_not_shift_committed_keys() {
        let assistant = Message {
            role: Role::Assistant,
            parts: vec![Part::Image {
                media_type: "image/png".into(),
                data: "AAA".into(),
            }],
        };
        let records = vec![message_record(9, assistant)];
        let without_live = build(&records, "", "", &HashSet::new());
        let with_live = build(&records, "more text", "reasoning", &HashSet::new());

        let key_without = without_live
            .lines
            .iter()
            .find_map(|line| line.image.map(|(key, _)| key))
            .unwrap();
        let key_with = with_live
            .lines
            .iter()
            .find_map(|line| line.image.map(|(key, _)| key))
            .unwrap();
        assert_eq!(key_without, key_with);
        assert_eq!(
            key_without,
            ImageKey {
                seq: 9,
                part: 0,
                content: None
            }
        );
    }

    #[test]
    fn agent_chat_resolves_when_call_and_output_share_a_seq() {
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "spawn_agent".into(),
            args: serde_json::json!({}),
        };
        let sub_chat = ChatId::from("c-sub");
        let assistant = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let output = message_record(
            1,
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: "1".into(),
                    result: ToolResult {
                        status: ToolStatus::Ok,
                        content: Vec::new(),
                        display: Some(ToolDisplay::Agent {
                            chat: sub_chat.clone(),
                        }),
                    },
                }],
            },
        );
        let records = vec![assistant, output];

        let built = build(&records, "", "", &HashSet::new());
        let fold_line = built
            .lines
            .iter()
            .find(|line| line.fold == Some(FoldId::Call(call.id.clone())))
            .expect("fold line for the call exists");
        assert_eq!(fold_line.agent_chat, Some(sub_chat));
    }

    #[test]
    fn highlight_chat_user_prefix_shifts_inline_paint() {
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: user("see `code` here"),
        })];
        let built = build(&records, "", "", &HashSet::new());
        let line = built
            .lines
            .iter()
            .find(|line| line.text.contains("code"))
            .expect("expected the user line");
        assert_eq!(line.text, "> see code here");
        match &line.paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&line.text[marks[0].0.clone()], "code");
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_non_diff_tool_output_stays_plain() {
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "shell_command".into(),
            args: serde_json::json!({}),
        };
        let assistant = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let output = message_record(
            2,
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: "1".into(),
                    result: ToolResult::text("+not a diff\n-still not a diff"),
                }],
            },
        );
        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call.id.clone()));
        let built = build(&[assistant, output], "", "", &expanded);
        let plus_line = built
            .lines
            .iter()
            .find(|line| line.text.contains("+not a diff"))
            .expect("expected the non-diff tool output line");
        assert_eq!(plus_line.paint, Paint::Plain);
    }

    #[test]
    fn highlight_chat_expanded_diff_pairs_rows_with_lines() {
        let call = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "edit_file".into(),
            args: serde_json::json!({}),
        };
        let assistant = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let output = message_record(
            2,
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: "1".into(),
                    result: ToolResult {
                        status: ToolStatus::Ok,
                        content: Vec::new(),
                        display: Some(ToolDisplay::Diff {
                            path: "a.rs".into(),
                            unified: "+added\n-removed\n".into(),
                        }),
                    },
                }],
            },
        );
        let mut expanded = HashSet::new();
        expanded.insert(FoldId::Call(call.id.clone()));
        let built = build(&[assistant, output], "", "", &expanded);

        let expected = unified_rows("a.rs", &["+added".to_string(), "-removed".to_string()]);
        let added = built
            .lines
            .iter()
            .find(|line| line.text == "  +added")
            .expect("expected the added diff line");
        let removed = built
            .lines
            .iter()
            .find(|line| line.text == "  -removed")
            .expect("expected the removed diff line");
        assert_eq!(added.paint, Paint::Diff(expected[0].clone()));
        assert_eq!(removed.paint, Paint::Diff(expected[1].clone()));
        assert_ne!(expected[0].kind, expected[1].kind);
    }
}
