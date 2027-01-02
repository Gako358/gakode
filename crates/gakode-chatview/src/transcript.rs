use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use gakode_contracts::{
    FinishKind, LogBody, LogRecord, Message, Part, Phase, Role, ToolCall, ToolContent, ToolDisplay,
    ToolResult, ToolStatus, own_tool, tool_label,
};
use gakode_core::{CallId, ChatId, TurnId, sanitize};
use gakode_highlight::unified_rows;
use serde_json::Value;

use crate::markdown::{Paint, flatten, flatten_lines};
use crate::paint::Tone;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineKind {
    User,
    Assistant,
    ToolFold,
    AgentFold,
    ThoughtFold,
    ToolBody,
    Notice,
    Divider,
}

impl LineKind {
    pub fn is_fold(self) -> bool {
        matches!(
            self,
            LineKind::ToolFold | LineKind::AgentFold | LineKind::ThoughtFold
        )
    }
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
    /// `chat` is `None` for the chat itself and set for a sub-agent's records.
    Thought {
        chat: Option<ChatId>,
        seq: u64,
        part: usize,
    },
    LiveThought,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CallDone {
    pub ok: bool,
    pub ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Pending { since: u64 },
    Done(CallDone),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TLine {
    pub text: String,
    pub fold: Option<FoldId>,
    pub path: Option<String>,
    /// Set when this fold line's call produced a `ToolDisplay::Agent { chat }` result, or is
    /// known live through `SubAgents::chats`, so the transcript can offer to open the chat.
    pub agent_chat: Option<ChatId>,
    pub message_start: bool,
    pub kind: LineKind,
    /// Row within the image block: 0 is the `[image]` caption, 1..=6 are the reserved rows
    /// painted in place over the original text.
    pub(crate) image: Option<(ImageKey, u8)>,
    pub(crate) paint: Paint,
    pub status: Option<Status>,
    pub level: u8,
    pub indent: u8,
    pub(crate) tones: Vec<(Range<usize>, Tone)>,
}

impl TLine {
    fn new(text: String, kind: LineKind) -> Self {
        TLine {
            text,
            fold: None,
            path: None,
            agent_chat: None,
            message_start: false,
            kind,
            image: None,
            paint: Paint::Plain,
            status: None,
            level: 0,
            indent: 0,
            tones: Vec::new(),
        }
    }
}

pub struct Built {
    pub lines: Vec<TLine>,
    pub text: String,
}

#[derive(Default)]
pub(crate) struct SubAgents {
    /// Started calls, from `AgentStarted`.
    pub chats: HashMap<CallId, ChatId>,
    /// Opened children. A key means the chat is watched.
    pub records: HashMap<ChatId, Vec<LogRecord>>,
}

pub(crate) struct LiveCall {
    pub call: Option<CallId>,
    pub label: String,
    pub agent: bool,
}

pub(crate) struct Live<'a> {
    pub text: &'a str,
    pub reasoning: &'a str,
    pub calls: &'a [LiveCall],
}

/// Rows 1..=6 are reserved for painting and stay empty, so no base64 reaches searchable text.
const IMAGE_ROWS: u8 = 6;

fn is_invisible(c: char) -> bool {
    let code = c as u32;
    code == 0x061C
        || (0x200B..=0x200F).contains(&code)
        || (0x2028..=0x2029).contains(&code)
        || (0x202A..=0x202E).contains(&code)
        || (0x2060..=0x2064).contains(&code)
        || (0x2066..=0x2069).contains(&code)
        || code == 0xFEFF
        || (0xE0000..=0xE007F).contains(&code)
}

fn escape_invisible(text: &str, is_invisible: impl Fn(char) -> bool) -> Cow<'_, str> {
    let clean = sanitize(text);
    if !clean.chars().any(&is_invisible) {
        return clean;
    }
    let mut out = String::with_capacity(clean.len());
    for c in clean.chars() {
        if is_invisible(c) {
            out.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Like `sanitize`, then replaces the bidirectional and zero-width characters it keeps
/// (U+061C, U+200B-200F, U+2028-2029, U+202A-202E, U+2060-2064, U+2066-2069, U+FEFF, the tag
/// characters U+E0000-E007F) with a visible `<U+XXXX>` escape, so a shown command, path or
/// argument can never look different from what runs.
pub(crate) fn visible(text: &str) -> Cow<'_, str> {
    escape_invisible(text, is_invisible)
}

/// Like `visible`, but for an ordinary reply rather than a tool call: it leaves U+200C-200F
/// alone, since emoji sequences and several languages' text rely on them.
pub(crate) fn visible_prose(text: &str) -> Cow<'_, str> {
    escape_invisible(text, |c| {
        is_invisible(c) && !(0x200C..=0x200F).contains(&(c as u32))
    })
}

pub fn build(records: &[LogRecord], expanded: &HashSet<FoldId>, agents: &SubAgents) -> Built {
    let lines = committed_lines(records, expanded, agents, None, 1);
    let text = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Built { lines, text }
}

/// Call -> its output, captured directly while scanning once. A later seq-based re-lookup
/// would pick the wrong record when two records share a `seq`, and would also make every
/// rebuild quadratic.
struct OutputInfo<'a> {
    index: usize,
    seq: u64,
    part: usize,
    at: u64,
    result: &'a ToolResult,
    /// True when the output message holds more than one `Part::ToolOutput` (a parallel step).
    multi: bool,
}

fn tool_outputs(records: &[LogRecord]) -> BTreeMap<CallId, OutputInfo<'_>> {
    let mut outputs = BTreeMap::new();
    for (index, record) in records.iter().enumerate() {
        if let LogBody::Message { message, .. } = &record.body {
            let multi = message
                .parts
                .iter()
                .filter(|part| matches!(part, Part::ToolOutput { .. }))
                .count()
                > 1;
            for (part_index, part) in message.parts.iter().enumerate() {
                if let Part::ToolOutput {
                    call_id, result, ..
                } = part
                {
                    outputs.insert(
                        call_id.clone(),
                        OutputInfo {
                            index,
                            seq: record.seq,
                            part: part_index,
                            at: record.at,
                            result,
                            multi,
                        },
                    );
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
        LineKind::User => Block::User,
        LineKind::Assistant => Block::Answer,
        LineKind::ToolFold | LineKind::AgentFold | LineKind::ThoughtFold | LineKind::ToolBody => {
            Block::Actions
        }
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
        lines.push(TLine::new(String::new(), LineKind::Assistant));
    }
}

fn push_plain(lines: &mut Vec<TLine>, text: String, kind: LineKind) {
    push_gap(lines, kind);
    lines.push(TLine::new(text, kind));
}

fn committed_lines(
    records: &[LogRecord],
    expanded: &HashSet<FoldId>,
    agents: &SubAgents,
    chat: Option<&ChatId>,
    depth: u8,
) -> Vec<TLine> {
    let outputs = tool_outputs(records);
    let mut lines = Vec::new();
    for (index, record) in records.iter().enumerate() {
        match &record.body {
            LogBody::Message { turn, message } => push_message(
                &mut lines, records, index, record.seq, record.at, turn, message, &outputs,
                expanded, agents, chat, depth,
            ),
            LogBody::Notice { text } => push_plain(
                &mut lines,
                visible_prose(text).into_owned(),
                LineKind::Notice,
            ),
            LogBody::Compaction { summary } => {
                push_plain(
                    &mut lines,
                    format!("--- compacted: {} ---", visible_prose(summary)),
                    LineKind::Divider,
                );
            }
            LogBody::TurnFinished { outcome, error, .. } => {
                let text = match outcome {
                    FinishKind::Completed => None,
                    FinishKind::Cancelled => Some("Prompt stopped".to_string()),
                    FinishKind::Interrupted => Some("Turn interrupted".to_string()),
                    FinishKind::Failed => Some(match error {
                        Some(message) => format!("Turn failed: {}", visible_prose(message)),
                        None => "Turn failed".to_string(),
                    }),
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

#[allow(clippy::too_many_arguments)]
fn push_message(
    lines: &mut Vec<TLine>,
    records: &[LogRecord],
    index: usize,
    seq: u64,
    at: u64,
    turn: &TurnId,
    message: &Message,
    outputs: &BTreeMap<CallId, OutputInfo<'_>>,
    expanded: &HashSet<FoldId>,
    agents: &SubAgents,
    chat: Option<&ChatId>,
    depth: u8,
) {
    let mut first = depth == 1;
    let text_indent = (depth - 1) * 3;

    if depth == 1
        && message.role == Role::User
        && message.parts.iter().any(|part| match part {
            Part::Text { text } => !text.trim().is_empty(),
            Part::Image { .. } => true,
            _ => false,
        })
    {
        push_gap(lines, LineKind::User);
    }

    for (part_index, part) in message.parts.iter().enumerate() {
        match part {
            Part::Text { text } => {
                if message.role == Role::User && depth > 1 {
                    continue;
                }
                let kind = if message.role == Role::User {
                    LineKind::User
                } else {
                    LineKind::Assistant
                };
                let flat_lines = flatten_lines(text);
                if kind == LineKind::Assistant && !flat_lines.is_empty() {
                    push_gap(lines, kind);
                }
                for flat in flat_lines {
                    let mut line = TLine::new(flat.text, kind);
                    line.paint = flat.paint;
                    line.message_start = first && depth == 1;
                    line.level = if kind == LineKind::User { 1 } else { 0 };
                    line.indent = text_indent;
                    lines.push(line);
                    first = false;
                }
            }
            Part::Reasoning { text, .. } => {
                let text = flatten(text);
                if text.trim().is_empty() {
                    continue;
                }
                let fold = FoldId::Thought {
                    chat: chat.cloned(),
                    seq,
                    part: part_index,
                };
                let open = expanded.contains(&fold);
                let arrow = if open { "⏷" } else { "⏵" };
                push_gap(lines, LineKind::ThoughtFold);
                let mut head = TLine::new(format!("{arrow} Thought"), LineKind::ThoughtFold);
                head.fold = Some(fold.clone());
                head.message_start = first && depth == 1;
                head.level = if open { depth } else { 0 };
                head.indent = text_indent;
                lines.push(head);
                first = false;
                if open {
                    let body_indent = depth * 3;
                    for content_line in text.lines() {
                        let mut body = TLine::new(content_line.to_string(), LineKind::ToolBody);
                        body.fold = Some(fold.clone());
                        body.indent = body_indent;
                        body.level = depth;
                        body.tones.push((0..body.text.len(), Tone::Key));
                        lines.push(body);
                    }
                }
            }
            Part::Image { .. } => {
                if message.role == Role::User && depth > 1 {
                    continue;
                }
                let kind = if message.role == Role::User {
                    LineKind::User
                } else {
                    LineKind::Assistant
                };
                if kind == LineKind::Assistant {
                    push_gap(lines, kind);
                }
                if depth > 1 {
                    let mut line = TLine::new("[image]".to_string(), kind);
                    line.indent = text_indent;
                    lines.push(line);
                    continue;
                }
                let key = ImageKey {
                    seq,
                    part: part_index,
                    content: None,
                };
                push_image_lines(lines, key, first, kind, "[image]");
                first = false;
            }
            Part::ToolCall { call } => {
                let output = outputs.get(&call.id);
                let agent = is_spawn_agent(&call.name);
                push_gap(
                    lines,
                    if agent {
                        LineKind::AgentFold
                    } else {
                        LineKind::ToolFold
                    },
                );
                push_tool(
                    lines,
                    records,
                    index,
                    at,
                    turn,
                    call,
                    output,
                    expanded,
                    agents,
                    first && depth == 1,
                    depth,
                );
                first = false;
            }
            Part::ToolOutput { .. } => {}
        }
    }
}

fn attention_between(records: &[LogRecord], call_index: usize, output_index: usize) -> bool {
    let (lo, hi) = if call_index < output_index {
        (call_index, output_index)
    } else {
        (output_index, call_index)
    };
    if hi <= lo + 1 {
        return false;
    }
    records[lo + 1..hi]
        .iter()
        .any(|record| matches!(&record.body, LogBody::AttentionResolved { .. }))
}

fn turn_finished(records: &[LogRecord], turn: &TurnId) -> bool {
    records
        .iter()
        .any(|record| matches!(&record.body, LogBody::TurnFinished { turn: t, .. } if t == turn))
}

fn call_status(
    records: &[LogRecord],
    call_index: usize,
    call_at: u64,
    call_turn: &TurnId,
    output: Option<&OutputInfo<'_>>,
) -> Status {
    match output {
        Some(info) => {
            let ok = info.result.status == ToolStatus::Ok;
            let ms = match &info.result.display {
                Some(ToolDisplay::Exec { duration_ms, .. }) => Some(*duration_ms),
                _ if info.multi
                    || info.result.status == ToolStatus::Denied
                    || attention_between(records, call_index, info.index) =>
                {
                    None
                }
                _ => Some(info.at.saturating_sub(call_at)),
            };
            Status::Done(CallDone { ok, ms })
        }
        None => {
            if turn_finished(records, call_turn) {
                Status::Done(CallDone {
                    ok: false,
                    ms: None,
                })
            } else {
                Status::Pending { since: call_at }
            }
        }
    }
}

fn display_path(
    call: &ToolCall,
    result: Option<&ToolResult>,
    preview: Option<&ToolDisplay>,
) -> Option<String> {
    match result.and_then(|r| r.display.as_ref()).or(preview) {
        Some(ToolDisplay::Diff { path, .. }) => Some(path.clone()),
        _ => call
            .args
            .get("path")
            .and_then(Value::as_str)
            .map(String::from),
    }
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

pub(crate) fn is_spawn_agent(name: &str) -> bool {
    own_tool(name) == Some("spawn_agent")
}

/// The name split at the last `__`, with own tools normalised to a single `gakode` server.
fn split_tool(name: &str) -> (String, &str) {
    if let Some(bare) = own_tool(name) {
        ("gakode".to_string(), bare)
    } else {
        match name.rsplit_once("__") {
            Some((server, bare)) => (server.to_string(), bare),
            None => (String::new(), name),
        }
    }
}

fn diff_counts(unified: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for (index, line) in unified.lines().enumerate() {
        if (index == 0 && line.starts_with("--- "))
            || (index == 1 && line.starts_with("+++ "))
            || line.starts_with("@@ ")
        {
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => added += 1,
            Some(b'-') => removed += 1,
            _ => {}
        }
    }
    (added, removed)
}

pub(crate) fn call_label(
    call: &ToolCall,
    result: Option<&ToolResult>,
    preview: Option<&ToolDisplay>,
) -> (String, Vec<(Range<usize>, Tone)>) {
    let phase = match result {
        None => Phase::Calling,
        Some(r) if r.status == ToolStatus::Denied => Phase::Rejected,
        Some(_) => Phase::Called,
    };
    let mut text = visible(&tool_label(call, phase)).into_owned();
    let mut tones = Vec::new();

    if let Some(ToolDisplay::Diff { path, unified }) =
        result.and_then(|r| r.display.as_ref()).or(preview)
    {
        let file = path
            .rsplit('/')
            .find(|s| !s.is_empty())
            .unwrap_or(path.as_str());
        let file = visible(file);
        if let Some(start) = text.rfind(file.as_ref()) {
            tones.push((start..start + file.len(), Tone::File));
        }
        let (added, removed) = diff_counts(unified);
        if added > 0 {
            text.push(' ');
            let start = text.len();
            text.push_str(&format!("+{added}"));
            tones.push((start..text.len(), Tone::Added));
        }
        if removed > 0 {
            text.push(' ');
            let start = text.len();
            text.push_str(&format!("-{removed}"));
            tones.push((start..text.len(), Tone::Removed));
        }
    }
    (text, tones)
}

fn body_line(call: &ToolCall, indent: u8, path: Option<&str>, text: String) -> TLine {
    let mut line = TLine::new(text, LineKind::ToolBody);
    line.fold = Some(FoldId::Call(call.id.clone()));
    line.path = path.map(String::from);
    line.indent = indent;
    line.level = (indent / 3).max(1);
    line
}

fn kv_line(call: &ToolCall, indent: u8, path: Option<&str>, key: &str, value: &str) -> TLine {
    let mut line = body_line(call, indent, path, format!("{key}: {value}"));
    line.tones.push((0..key.len() + 1, Tone::Key));
    if !value.is_empty() {
        line.tones
            .push((key.len() + 2..line.text.len(), Tone::Value));
    }
    line
}

/// `kv_line`, except a `value` with an embedded `\n` gets the key alone on its own line and
/// each of its own lines indented below, like an argument's continuation: ratatui drops an
/// embedded `\n` rather than treating it as a row break, so no `TLine::text` may contain one.
fn kv_lines(call: &ToolCall, indent: u8, path: Option<&str>, key: &str, value: &str) -> Vec<TLine> {
    if !value.contains('\n') {
        return vec![kv_line(call, indent, path, key, value)];
    }
    let mut head = body_line(call, indent, path, format!("{key}:"));
    head.tones.push((0..key.len() + 1, Tone::Key));
    let mut lines = vec![head];
    for line in value.lines() {
        lines.push(body_line(call, indent, path, format!("  {line}")));
    }
    lines
}

/// One `TLine` per source line of the raw path, File-toned: ratatui drops an embedded `\n`
/// rather than treating it as a row break, so no `TLine::text` may contain one.
fn path_lines(call: &ToolCall, indent: u8, path: Option<&str>) -> Vec<TLine> {
    let visible_path = visible(path.unwrap_or_default());
    let mut raw_lines: Vec<&str> = visible_path.lines().collect();
    if raw_lines.is_empty() {
        raw_lines.push("");
    }
    raw_lines
        .into_iter()
        .map(|raw| {
            let text = raw.to_string();
            let len = text.len();
            let mut line = body_line(call, indent, path, text);
            line.tones.push((0..len, Tone::File));
            line
        })
        .collect()
}

/// For matching against a child's stored (unescaped) task text; use `visible_arg` to display
/// an argument instead.
fn string_arg(call: &ToolCall, key: &str) -> String {
    call.args
        .get(key)
        .and_then(Value::as_str)
        .map(|s| sanitize(s).into_owned())
        .unwrap_or_default()
}

fn visible_arg(call: &ToolCall, key: &str) -> String {
    call.args
        .get(key)
        .and_then(Value::as_str)
        .map(|s| visible(s).into_owned())
        .unwrap_or_default()
}

fn arg_lines(call: &ToolCall, args: &Value, path: Option<&str>, indent: u8) -> Vec<TLine> {
    let Some(map) = args.as_object().filter(|map| !map.is_empty()) else {
        return Vec::new();
    };
    let mut head = body_line(call, indent, path, "Arguments:".to_string());
    head.tones.push((0.."Arguments:".len(), Tone::Key));
    let mut lines = vec![head];
    for (key, value) in map {
        let value_text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        // A key is one name, not a multi-line value: an embedded `\n` in it is flattened
        // rather than split, so it still reads as a single `key: value` line.
        let key = visible(key).replace('\n', " ");
        let value_text = visible(&value_text);
        if value_text.contains('\n') {
            let mut head = body_line(call, indent, path, format!("  {key}:"));
            let len = head.text.len();
            head.tones.push((2..len, Tone::Key));
            lines.push(head);
            for content_line in value_text.lines() {
                lines.push(body_line(call, indent, path, format!("    {content_line}")));
            }
        } else {
            let mut line = body_line(call, indent, path, format!("  {key}: {value_text}"));
            line.tones.push((2..2 + key.len() + 1, Tone::Key));
            line.tones
                .push((2 + key.len() + 2..line.text.len(), Tone::Value));
            lines.push(line);
        }
    }
    lines
}

/// Every argument the call's own branch of `call_body` left without a line of its own, each as
/// a plain `name: value` line: otherwise nothing on screen reveals e.g. that an approved
/// command keeps running in the background once it returns.
fn other_arg_lines(
    call: &ToolCall,
    args: &Value,
    shown: &[&str],
    path: Option<&str>,
    indent: u8,
) -> Vec<TLine> {
    let Some(map) = args.as_object() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for (key, value) in map {
        if value.is_null() || shown.contains(&key.as_str()) {
            continue;
        }
        let value_text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string);
        let key = visible(key).replace('\n', " ");
        lines.extend(kv_lines(call, indent, path, &key, &visible(&value_text)));
    }
    lines
}

fn output_lines(
    call: &ToolCall,
    result: Option<&ToolResult>,
    path: Option<&str>,
    indent: u8,
) -> Vec<TLine> {
    let Some(result) = result else {
        return Vec::new();
    };
    let mut head = body_line(call, indent, path, "Output:".to_string());
    head.tones.push((0.."Output:".len(), Tone::Key));
    let mut lines = vec![head];
    for content in &result.content {
        match content {
            ToolContent::Text { text } => {
                for line in visible(text).lines() {
                    lines.push(body_line(call, indent, path, format!("  {line}")));
                }
            }
            ToolContent::Image { .. } => {
                let mut line = body_line(call, indent, path, "  [image]".to_string());
                line.image = Some(IMAGE_PLACEHOLDER);
                lines.push(line);
            }
        }
    }
    lines
}

/// Marks a body line `splice_images` must still resolve into a real `ImageKey`, distinct from
/// `None` (no image) and from any ordinary text that happens to end in "[image]".
const IMAGE_PLACEHOLDER: (ImageKey, u8) = (
    ImageKey {
        seq: u64::MAX,
        part: usize::MAX,
        content: None,
    },
    u8::MAX,
);

/// `call_body` cannot place a real image (it has no `seq`/`part` to key it by), so it leaves a
/// placeholder that `push_tool` fills in, in content order, once it has the output record.
fn splice_images(lines: &mut Vec<TLine>, info: &OutputInfo<'_>) {
    let mut image_indices = info
        .result
        .content
        .iter()
        .enumerate()
        .filter(|(_, content)| matches!(content, ToolContent::Image { .. }))
        .map(|(index, _)| index);

    let mut index = 0;
    while index < lines.len() {
        if lines[index].image == Some(IMAGE_PLACEHOLDER)
            && let Some(content_index) = image_indices.next()
        {
            let key = ImageKey {
                seq: info.seq,
                part: info.part,
                content: Some(content_index),
            };
            let fold = lines[index].fold.clone();
            let path = lines[index].path.clone();
            let indent = lines[index].indent;
            let level = lines[index].level;
            let kind = lines[index].kind;
            lines[index].image = Some((key, 0));
            for row in 1..=IMAGE_ROWS {
                let mut extra = TLine::new(String::new(), kind);
                extra.fold = fold.clone();
                extra.path = path.clone();
                extra.indent = indent;
                extra.level = level;
                extra.image = Some((key, row));
                lines.insert(index + row as usize, extra);
            }
            index += IMAGE_ROWS as usize;
        }
        index += 1;
    }
}

/// Resets any unresolved `IMAGE_PLACEHOLDER` back to `None`: a child's tool-result image is
/// never spliced in (its keys are scoped to the child's own records, which the caller does not
/// hold), so it stays the plain `[image]` caption.
fn clear_image_placeholders(lines: &mut [TLine]) {
    for line in lines {
        if line.image == Some(IMAGE_PLACEHOLDER) {
            line.image = None;
        }
    }
}

pub(crate) fn call_body(
    call: &ToolCall,
    result: Option<&ToolResult>,
    preview: Option<&ToolDisplay>,
    indent: u8,
) -> Vec<TLine> {
    let path = display_path(call, result, preview);

    if is_spawn_agent(&call.name) {
        let mut lines = kv_lines(
            call,
            indent,
            path.as_deref(),
            "Agent",
            &visible_arg(call, "agent"),
        );
        if let Some(model) = call.args.get("model").and_then(Value::as_str) {
            lines.extend(kv_lines(
                call,
                indent,
                path.as_deref(),
                "Model",
                &visible(model),
            ));
        }
        if let Some(variant) = call.args.get("variant").and_then(Value::as_str) {
            lines.extend(kv_lines(
                call,
                indent,
                path.as_deref(),
                "Variant",
                &visible(variant),
            ));
        }
        lines.extend(kv_lines(
            call,
            indent,
            path.as_deref(),
            "Task",
            &visible_arg(call, "task"),
        ));
        lines.extend(other_arg_lines(
            call,
            &call.args,
            &["agent", "model", "variant", "task"],
            path.as_deref(),
            indent,
        ));
        return lines;
    }

    if own_tool(&call.name) == Some("ask_user") {
        return match result {
            Some(r) if r.status != ToolStatus::Ok => {
                vec![body_line(
                    call,
                    indent,
                    path.as_deref(),
                    "→ cancelled".to_string(),
                )]
            }
            Some(r) => {
                let answer = r
                    .content
                    .iter()
                    .find_map(|content| match content {
                        ToolContent::Text { text } => Some(visible(text).into_owned()),
                        ToolContent::Image { .. } => None,
                    })
                    .unwrap_or_default();
                let mut lines = answer.lines();
                let mut out = vec![body_line(
                    call,
                    indent,
                    path.as_deref(),
                    format!("→ {}", lines.next().unwrap_or_default()),
                )];
                out.extend(
                    lines.map(|line| body_line(call, indent, path.as_deref(), line.to_string())),
                );
                out
            }
            None => Vec::new(),
        };
    }

    if let Some(ToolDisplay::Diff { unified, .. }) =
        result.and_then(|r| r.display.as_ref()).or(preview)
    {
        let (_, name) = split_tool(&call.name);
        let mut lines = kv_lines(call, indent, path.as_deref(), "Tool", &visible(name));
        lines.extend(path_lines(call, indent, path.as_deref()));
        let raw = diff_lines(unified);
        let rows = unified_rows(path.as_deref().unwrap_or_default(), &raw);
        for (line, row) in raw.into_iter().zip(rows) {
            let mut tline = body_line(call, indent, path.as_deref(), line);
            tline.paint = Paint::Diff(row);
            lines.push(tline);
        }
        lines.extend(other_arg_lines(
            call,
            &call.args,
            &["path", "content", "original_content", "new_content"],
            path.as_deref(),
            indent,
        ));
        return lines;
    }

    if matches!(own_tool(&call.name), Some("shell_command") | Some("git")) {
        let command = call
            .args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let visible_command = visible(command);
        let tone = if result.is_some() {
            Tone::Approved
        } else {
            Tone::Command
        };
        // One `TLine` per source line (ratatui drops an embedded `\n`); every line of the
        // command keeps the same tone, since it is all one command.
        let mut command_lines = visible_command.lines();
        let mut cmd = body_line(
            call,
            indent,
            path.as_deref(),
            format!("$ {}", command_lines.next().unwrap_or_default()),
        );
        cmd.tones.push((0..1, Tone::Key));
        let len = cmd.text.len();
        cmd.tones.push((2..len, tone));
        let mut lines = vec![cmd];
        for line in command_lines {
            let mut cont = body_line(call, indent, path.as_deref(), line.to_string());
            let len = cont.text.len();
            cont.tones.push((0..len, tone));
            lines.push(cont);
        }
        if let Some(dir) = call.args.get("working_directory").and_then(Value::as_str) {
            let visible_dir = visible(dir);
            let mut dir_lines = visible_dir.lines();
            lines.push(body_line(
                call,
                indent,
                path.as_deref(),
                format!("in {}", dir_lines.next().unwrap_or_default()),
            ));
            for line in dir_lines {
                lines.push(body_line(call, indent, path.as_deref(), line.to_string()));
            }
        }
        lines.extend(other_arg_lines(
            call,
            &call.args,
            &["command", "working_directory"],
            path.as_deref(),
            indent,
        ));
        lines.extend(output_lines(call, result, path.as_deref(), indent));
        return lines;
    }

    let (server, name) = split_tool(&call.name);
    let mut lines = kv_lines(call, indent, path.as_deref(), "Tool", &visible(name));
    lines.extend(kv_lines(
        call,
        indent,
        path.as_deref(),
        "Server",
        &visible(&server),
    ));
    lines.extend(arg_lines(call, &call.args, path.as_deref(), indent));
    lines.extend(output_lines(call, result, path.as_deref(), indent));
    lines
}

/// Among the child's records, the turn whose user message equals `task`, newest match first,
/// else the newest turn: a child chat can be resumed by several calls with different tasks.
fn select_child_turn(records: &[LogRecord], task: &str) -> Option<TurnId> {
    let mut last: Option<TurnId> = None;
    let mut matched: Option<TurnId> = None;
    for record in records {
        if let LogBody::Message { turn, message } = &record.body {
            last = Some(turn.clone());
            let is_match = message.role == Role::User
                && message
                    .parts
                    .iter()
                    .any(|part| matches!(part, Part::Text { text } if text == task));
            if is_match {
                matched = Some(turn.clone());
            }
        }
    }
    matched.or(last)
}

#[allow(clippy::too_many_arguments)]
fn push_tool(
    lines: &mut Vec<TLine>,
    records: &[LogRecord],
    index: usize,
    at: u64,
    turn: &TurnId,
    call: &ToolCall,
    output: Option<&OutputInfo<'_>>,
    expanded: &HashSet<FoldId>,
    agents: &SubAgents,
    message_start: bool,
    depth: u8,
) {
    if own_tool(&call.name) == Some("task") {
        let failed = output.is_some_and(|info| info.result.status != ToolStatus::Ok);
        if !failed {
            return;
        }
    }

    let result = output.map(|info| info.result);
    let fold = FoldId::Call(call.id.clone());
    let open = expanded.contains(&fold);
    let agent = is_spawn_agent(&call.name);
    let kind = if agent {
        LineKind::AgentFold
    } else {
        LineKind::ToolFold
    };
    let arrow = if open { "⏷" } else { "⏵" };
    let (label_text, tones) = call_label(call, result, None);
    let prefix = arrow.len() + 1;
    let path = display_path(call, result, None);
    let agent_chat = tool_agent_chat(result).or_else(|| agents.chats.get(&call.id).cloned());
    let status = call_status(records, index, at, turn, output);
    let level = if open { depth } else { 0 };
    let label_indent = (depth - 1) * 3;

    let mut label_line = TLine::new(format!("{arrow} {label_text}"), kind);
    label_line.fold = Some(fold.clone());
    label_line.path = path.clone();
    label_line.agent_chat = agent_chat.clone();
    label_line.message_start = message_start;
    label_line.status = Some(status);
    label_line.level = level;
    label_line.indent = label_indent;
    label_line.tones = tones
        .into_iter()
        .map(|(range, tone)| (range.start + prefix..range.end + prefix, tone))
        .collect();
    lines.push(label_line);

    if !open {
        return;
    }

    let body_indent = depth * 3;
    if agent {
        let header = call_body(call, result, None, body_indent);
        lines.extend(header);

        let mut blank = TLine::new(String::new(), LineKind::ToolBody);
        blank.fold = Some(fold.clone());
        blank.indent = body_indent;
        blank.level = depth;
        lines.push(blank);

        if let Some(chat) = &agent_chat
            && let Some(child_records) = agents.records.get(chat)
        {
            let task = string_arg(call, "task");
            if let Some(child_turn) = select_child_turn(child_records, &task) {
                // Besides the chosen turn's own messages, keep its TurnFinished (otherwise a
                // call in a stopped child looks pending again) and every AttentionResolved
                // (which carries no turn of its own, but a sub-agent never interleaves two
                // turns, so none from elsewhere can fall between this turn's records).
                let filtered: Vec<LogRecord> = child_records
                    .iter()
                    .filter(|record| match &record.body {
                        LogBody::Message { turn, .. } | LogBody::TurnFinished { turn, .. } => {
                            *turn == child_turn
                        }
                        LogBody::AttentionResolved { .. } => true,
                        _ => false,
                    })
                    .cloned()
                    .collect();
                lines.extend(committed_lines(
                    &filtered,
                    expanded,
                    &SubAgents::default(),
                    Some(chat),
                    depth + 1,
                ));
            }
        }

        let mut out = output_lines(call, result, path.as_deref(), body_indent);
        if depth == 1 {
            if let Some(info) = output {
                splice_images(&mut out, info);
            }
        } else {
            clear_image_placeholders(&mut out);
        }
        lines.extend(out);
    } else {
        let mut body = call_body(call, result, None, body_indent);
        if depth == 1 {
            if let Some(info) = output {
                splice_images(&mut body, info);
            }
        } else {
            clear_image_placeholders(&mut body);
        }
        lines.extend(body);
    }
}

fn push_image_lines(
    lines: &mut Vec<TLine>,
    key: ImageKey,
    message_start: bool,
    kind: LineKind,
    caption: &str,
) {
    let level = if kind == LineKind::User { 1 } else { 0 };
    let mut head = TLine::new(caption.to_string(), kind);
    head.message_start = message_start;
    head.image = Some((key, 0));
    head.level = level;
    lines.push(head);
    for row in 1..=IMAGE_ROWS {
        let mut extra = TLine::new(String::new(), kind);
        extra.image = Some((key, row));
        extra.level = level;
        lines.push(extra);
    }
}

pub fn diff_lines(unified: &str) -> Vec<String> {
    visible(unified).lines().map(str::to_string).collect()
}

pub(crate) fn append_live(
    lines: &mut Vec<TLine>,
    text: &mut String,
    live: &Live<'_>,
    expanded: &HashSet<FoldId>,
) {
    let start = lines.len();
    push_live_lines(lines, live, expanded);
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

fn push_live_lines(lines: &mut Vec<TLine>, live: &Live<'_>, expanded: &HashSet<FoldId>) {
    if !live.reasoning.is_empty() {
        let open = expanded.contains(&FoldId::LiveThought);
        let arrow = if open { "⏷" } else { "⏵" };
        push_gap(lines, LineKind::ThoughtFold);
        let mut head = TLine::new(format!("{arrow} Thinking..."), LineKind::ThoughtFold);
        head.fold = Some(FoldId::LiveThought);
        lines.push(head);
        if open {
            for content_line in visible_prose(live.reasoning).lines() {
                let mut body = TLine::new(content_line.to_string(), LineKind::ToolBody);
                body.fold = Some(FoldId::LiveThought);
                body.indent = 3;
                body.level = 1;
                let len = body.text.len();
                body.tones.push((0..len, Tone::Key));
                lines.push(body);
            }
        }
    }

    let flat_lines = flatten_lines(live.text);
    if !flat_lines.is_empty() {
        push_gap(lines, LineKind::Assistant);
    }
    for flat in flat_lines {
        let mut line = TLine::new(flat.text, LineKind::Assistant);
        line.paint = flat.paint;
        lines.push(line);
    }

    for call in live.calls {
        // A committed record for this call can arrive before the live event it superseded is
        // cleared; without this the same call would be shown twice for one render.
        if let Some(id) = &call.call
            && lines
                .iter()
                .any(|line| line.fold == Some(FoldId::Call(id.clone())))
        {
            continue;
        }
        let kind = if call.agent {
            LineKind::AgentFold
        } else {
            LineKind::ToolFold
        };
        push_gap(lines, kind);
        lines.push(TLine::new(call.label.clone(), kind));
    }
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

    fn record_at(seq: u64, at: u64, body: LogBody) -> LogRecord {
        LogRecord {
            v: 1,
            seq,
            at,
            body,
        }
    }

    fn message_record(seq: u64, message: Message) -> LogRecord {
        record_at(
            seq,
            0,
            LogBody::Message {
                turn: gakode_core::TurnId::new(),
                message,
            },
        )
    }

    fn message_record_turn(seq: u64, at: u64, turn: TurnId, message: Message) -> LogRecord {
        record_at(seq, at, LogBody::Message { turn, message })
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::Text { text: text.into() }],
        }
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
            name: "gakode__shell_command".into(),
            args: serde_json::json!({ "command": command, "timeout": 5 }),
        }
    }

    fn view_image_call(path: &str) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "view_image".into(),
            args: serde_json::json!({ "path": path }),
        }
    }

    fn edit_file_call(path: &str) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__edit_file".into(),
            args: serde_json::json!({ "path": path, "original_content": "a", "new_content": "b" }),
        }
    }

    fn spawn_agent_call(agent: &str, task: &str) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__spawn_agent".into(),
            args: serde_json::json!({ "agent": agent, "task": task }),
        }
    }

    fn task_call(op: &str) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__task".into(),
            args: serde_json::json!({ "op": op }),
        }
    }

    fn ask_user_call(question: &str) -> ToolCall {
        ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__ask_user".into(),
            args: serde_json::json!({ "question": question }),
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

    fn tool_pair(
        seq_call: u64,
        seq_output: u64,
        call: ToolCall,
        result: ToolResult,
    ) -> (CallId, LogRecord, LogRecord) {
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

    fn no_agents() -> SubAgents {
        SubAgents::default()
    }

    fn label_line<'a>(built: &'a Built, call_id: &CallId) -> &'a TLine {
        built
            .lines
            .iter()
            .find(|line| {
                line.fold == Some(FoldId::Call(call_id.clone()))
                    && (line.text.starts_with('⏵') || line.text.starts_with('⏷'))
            })
            .expect("expected a label line")
    }

    #[test]
    fn user_text_has_no_header_or_prefix() {
        let records = vec![message_record(1, user("fix it"))];
        let built = build(&records, &HashSet::new(), &no_agents());
        assert_eq!(built.text, "fix it");
        assert_eq!(built.lines[0].kind, LineKind::User);
        assert_eq!(built.lines[0].level, 1);
    }

    #[test]
    fn prompts_and_actions_stack_between_answers() {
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
        let built = build(&records, &HashSet::new(), &no_agents());
        assert_eq!(
            built.text,
            "fix it\n\n⏵ Thought\n\nlooking\n\n⏵ $ ls\n⏵ $ pwd\n\ndone"
        );
    }

    #[test]
    fn a_thought_opens_on_its_own() {
        let records = vec![assistant(vec![Part::Reasoning {
            text: "secret plan".into(),
            opaque: None,
        }])];
        let expanded = HashSet::from([FoldId::Thought {
            chat: None,
            seq: 9,
            part: 0,
        }]);
        let built = build(&records, &expanded, &no_agents());
        assert_eq!(built.text, "⏷ Thought\nsecret plan");
    }

    #[test]
    fn a_view_image_call_is_labelled_and_opens_to_show_arguments() {
        let call = view_image_call("a.png");
        let id = FoldId::Call(call.id.clone());
        let records = vec![message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call }],
            },
        )];
        let folded = build(&records, &HashSet::new(), &no_agents());
        assert_eq!(folded.text, "⏵ Viewing a.png");

        let opened = build(&records, &HashSet::from([id]), &no_agents());
        assert!(opened.text.contains("Arguments:"), "got: {}", opened.text);
    }

    #[test]
    fn a_denied_call_is_rejected_with_no_ok_mark_in_the_text() {
        let mut result = image_result(Vec::new(), Some("no such file"));
        result.status = ToolStatus::Denied;
        let (call_id, call, output) = tool_pair(1, 2, view_image_call("a.png"), result);
        let built = build(&[call, output], &HashSet::new(), &no_agents());
        assert!(!built.text.contains('✕'));
        let line = label_line(&built, &call_id);
        assert_eq!(
            line.status,
            Some(Status::Done(CallDone {
                ok: false,
                ms: None
            }))
        );
    }

    #[test]
    fn a_finished_call_carries_its_result_and_duration() {
        let (call_id, call, output) = tool_pair(
            1,
            2,
            view_image_call("a.png"),
            image_result(Vec::new(), Some("ok")),
        );
        let mut output = output;
        output.at = 42;
        let built = build(&[call, output], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call_id);
        assert_eq!(
            line.status,
            Some(Status::Done(CallDone {
                ok: true,
                ms: Some(42)
            }))
        );
    }

    #[test]
    fn duration_is_unknown_for_parallel_denied_or_approved_calls() {
        let call = view_image_call("a.png");
        let assistant = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let other_call = view_image_call("b.png");
        let output = message_record(
            2,
            Message {
                role: Role::User,
                parts: vec![
                    Part::ToolOutput {
                        call_id: call.id.clone(),
                        provider_id: "1".into(),
                        result: image_result(Vec::new(), Some("ok")),
                    },
                    Part::ToolOutput {
                        call_id: other_call.id.clone(),
                        provider_id: "1".into(),
                        result: image_result(Vec::new(), Some("ok")),
                    },
                ],
            },
        );
        let built = build(&[assistant, output], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call.id);
        assert_eq!(
            line.status,
            Some(Status::Done(CallDone { ok: true, ms: None }))
        );

        let mut denied = image_result(Vec::new(), None);
        denied.status = ToolStatus::Denied;
        let (call_id, call, output) = tool_pair(1, 2, view_image_call("c.png"), denied);
        let built = build(&[call, output], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call_id);
        assert_eq!(
            line.status,
            Some(Status::Done(CallDone {
                ok: false,
                ms: None
            }))
        );

        let waited_call = view_image_call("d.png");
        let assistant = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall {
                    call: waited_call.clone(),
                }],
            },
        );
        let resolved = record_at(
            2,
            0,
            LogBody::AttentionResolved {
                id: gakode_core::AttentionId::new(),
                tool: None,
                decision: gakode_contracts::Decision::Allow,
            },
        );
        let mut output = message_record(
            3,
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: waited_call.id.clone(),
                    provider_id: "1".into(),
                    result: image_result(Vec::new(), Some("ok")),
                }],
            },
        );
        output.at = 999;
        let built = build(
            &[assistant, resolved, output],
            &HashSet::new(),
            &no_agents(),
        );
        let line = label_line(&built, &waited_call.id);
        assert_eq!(
            line.status,
            Some(Status::Done(CallDone { ok: true, ms: None })),
            "a real AttentionResolved record between the call and its output must hide ms even \
             though it would otherwise be Some(999)"
        );
    }

    #[test]
    fn a_call_after_an_interrupted_turn_is_failed() {
        let turn = TurnId::new();
        let call = view_image_call("a.png");
        let assistant = message_record_turn(
            1,
            0,
            turn.clone(),
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let finished = record_at(
            2,
            0,
            LogBody::TurnFinished {
                turn,
                outcome: FinishKind::Interrupted,
                error: None,
            },
        );
        let built = build(&[assistant, finished], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call.id);
        assert_eq!(
            line.status,
            Some(Status::Done(CallDone {
                ok: false,
                ms: None
            }))
        );
        assert!(built.text.contains("Turn interrupted"));
    }

    #[test]
    fn a_pending_call_with_no_turn_finished_is_pending() {
        let call = view_image_call("a.png");
        let assistant = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: call.clone() }],
            },
        );
        let built = build(&[assistant], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call.id);
        assert_eq!(line.status, Some(Status::Pending { since: 0 }));
    }

    #[test]
    fn edit_labels_count_changed_lines() {
        let mut result = image_result(Vec::new(), None);
        result.display = Some(ToolDisplay::Diff {
            path: "theme.rs".into(),
            unified: "--- a\n+++ b\n@@ -1,1 +1,3 @@\n+one\n+two\n-old\n".into(),
        });
        let (call_id, call, output) = tool_pair(1, 2, edit_file_call("theme.rs"), result);
        let built = build(&[call, output], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call_id);
        assert!(line.text.contains("+2"), "got: {}", line.text);
        assert!(line.text.contains("-1"), "got: {}", line.text);
        assert!(
            line.tones
                .iter()
                .any(|(_, tone)| matches!(tone, Tone::File))
        );
    }

    #[test]
    fn task_calls_are_hidden_unless_failed() {
        let ok_call = task_call("clear");
        let ok = message_record(
            1,
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: ok_call }],
            },
        );
        let built = build(&[ok], &HashSet::new(), &no_agents());
        assert_eq!(built.text, "");

        let failing_call = task_call("clear");
        let mut error = ToolResult::error("no such task");
        error.status = ToolStatus::Error;
        let (call_id, call, output) = tool_pair(1, 2, failing_call, error);
        let built = build(&[call, output], &HashSet::new(), &no_agents());
        let line = label_line(&built, &call_id);
        assert!(line.text.contains("Clearing tasks"), "got: {}", line.text);
    }

    #[test]
    fn a_question_denied_by_cancel_shows_cancelled_not_the_deny_reason() {
        // The UI's Cancel key sends Decision::Deny, so gakode-gateway's ask_user answers a
        // cancelled question with ToolStatus::Denied, not Cancelled.
        let mut denied = ToolResult::error("The user cancelled the question");
        denied.status = ToolStatus::Denied;
        let (call_id, call, output) = tool_pair(1, 2, ask_user_call("Proceed?"), denied);
        let expanded = HashSet::from([FoldId::Call(call_id)]);
        let built = build(&[call, output], &expanded, &no_agents());
        assert!(built.text.contains("→ cancelled"), "got: {}", built.text);
        assert!(!built.text.contains("The user cancelled the question"));
    }

    #[test]
    fn a_question_answered_ok_shows_the_answer() {
        let (call_id, call, output) = tool_pair(
            1,
            2,
            ask_user_call("Proceed?"),
            image_result(Vec::new(), Some("yes")),
        );
        let expanded = HashSet::from([FoldId::Call(call_id)]);
        let built = build(&[call, output], &expanded, &no_agents());
        assert!(built.text.contains("→ yes"), "got: {}", built.text);
    }

    #[test]
    fn a_child_block_is_built_like_its_parents() {
        let task = "Find every caller of parse_diff.";
        let spawn = spawn_agent_call("explorer", task);
        let (spawn_id, spawn_call, spawn_output) = tool_pair(
            1,
            2,
            spawn,
            ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent {
                    chat: ChatId::from("c-child"),
                }),
            },
        );

        let child_turn = TurnId::new();
        let child_call = shell_call("grep parse_diff");
        let child_assistant = message_record_turn(
            1,
            0,
            child_turn.clone(),
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall { call: child_call }],
            },
        );
        let child_records = vec![
            message_record_turn(0, 0, child_turn, user(task)),
            child_assistant,
        ];

        let mut agents = SubAgents::default();
        agents
            .records
            .insert(ChatId::from("c-child"), child_records);

        let expanded = HashSet::from([FoldId::Call(spawn_id)]);
        let built = build(&[spawn_call, spawn_output], &expanded, &agents);
        assert!(built.text.contains("Agent: explorer"));
        assert!(built.text.contains("Task: Find every caller"));
        assert!(built.text.contains("⏵ $ grep parse_diff"));
    }

    #[test]
    fn a_resumed_sub_agent_shows_the_run_of_its_own_task() {
        let chat = ChatId::from("c-child");
        let turn_a = TurnId::new();
        let turn_b = TurnId::new();
        let child_records = vec![
            message_record_turn(0, 0, turn_a.clone(), user("first task")),
            message_record_turn(
                1,
                0,
                turn_a,
                Message {
                    role: Role::Assistant,
                    parts: vec![text_part("first reply")],
                },
            ),
            message_record_turn(2, 0, turn_b.clone(), user("second task")),
            message_record_turn(
                3,
                0,
                turn_b,
                Message {
                    role: Role::Assistant,
                    parts: vec![text_part("second reply")],
                },
            ),
        ];
        let mut agents = SubAgents::default();
        agents.records.insert(chat.clone(), child_records);

        let spawn = spawn_agent_call("explorer", "second task");
        let (spawn_id, spawn_call, spawn_output) = tool_pair(
            1,
            2,
            spawn,
            ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent { chat }),
            },
        );
        let expanded = HashSet::from([FoldId::Call(spawn_id)]);
        let built = build(&[spawn_call, spawn_output], &expanded, &agents);
        assert!(built.text.contains("second reply"));
        assert!(!built.text.contains("first reply"));
    }

    #[test]
    fn child_thoughts_do_not_share_folds_with_the_parent() {
        let chat = ChatId::from("c-child");
        let turn = TurnId::new();
        let child_records = vec![
            message_record_turn(0, 0, turn.clone(), user("task")),
            message_record_turn(
                1,
                0,
                turn,
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::Reasoning {
                        text: "child thinking".into(),
                        opaque: None,
                    }],
                },
            ),
        ];
        let mut agents = SubAgents::default();
        agents.records.insert(chat.clone(), child_records);

        let spawn = spawn_agent_call("explorer", "task");
        let (spawn_id, spawn_call, spawn_output) = tool_pair(
            1,
            2,
            spawn,
            ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent { chat: chat.clone() }),
            },
        );
        let child_thought = FoldId::Thought {
            chat: Some(chat),
            seq: 1,
            part: 0,
        };
        let parent_thought = FoldId::Thought {
            chat: None,
            seq: 1,
            part: 0,
        };
        let expanded = HashSet::from([FoldId::Call(spawn_id.clone()), child_thought]);
        let built = build(
            &[spawn_call.clone(), spawn_output.clone()],
            &expanded,
            &agents,
        );
        assert!(built.text.contains("child thinking"));

        // The same seq/part, but scoped to the parent chat (`chat: None`): opening it must not
        // also open the child's thought of the same shape.
        let expanded_parent_only = HashSet::from([FoldId::Call(spawn_id), parent_thought]);
        let built_closed = build(&[spawn_call, spawn_output], &expanded_parent_only, &agents);
        assert!(!built_closed.text.contains("child thinking"));
    }

    #[test]
    fn a_child_image_never_uses_parent_bytes() {
        let chat = ChatId::from("c-child");
        let turn = TurnId::new();
        let child_view_id = CallId::new();
        let child_view_call = ToolCall {
            id: child_view_id.clone(),
            provider_id: "1".into(),
            name: "view_image".into(),
            args: serde_json::json!({ "path": "child.png" }),
        };
        let child_view_result = ToolResult {
            status: ToolStatus::Ok,
            content: vec![ToolContent::Image {
                media_type: "image/png".into(),
                data: "child-tool-bytes".into(),
            }],
            display: None,
        };
        let child_records = vec![
            message_record_turn(0, 0, turn.clone(), user("task")),
            message_record_turn(
                1,
                0,
                turn.clone(),
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::Image {
                        media_type: "image/png".into(),
                        data: "child-bytes".into(),
                    }],
                },
            ),
            message_record_turn(
                2,
                0,
                turn.clone(),
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::ToolCall {
                        call: child_view_call.clone(),
                    }],
                },
            ),
            message_record_turn(
                3,
                0,
                turn,
                Message {
                    role: Role::User,
                    parts: vec![Part::ToolOutput {
                        call_id: child_view_id.clone(),
                        provider_id: "1".into(),
                        result: child_view_result,
                    }],
                },
            ),
        ];
        let mut agents = SubAgents::default();
        agents.records.insert(chat.clone(), child_records);

        let spawn = spawn_agent_call("explorer", "task");
        let (spawn_id, spawn_call, spawn_output) = tool_pair(
            1,
            2,
            spawn,
            ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent { chat }),
            },
        );
        let expanded = HashSet::from([FoldId::Call(spawn_id), FoldId::Call(child_view_id.clone())]);
        let built = build(&[spawn_call, spawn_output], &expanded, &agents);
        assert!(built.text.contains("[image]"));
        assert!(!built.text.contains("child-bytes"));
        assert!(!built.text.contains("child-tool-bytes"));
        assert!(
            built
                .lines
                .iter()
                .filter(|line| line.text == "[image]" || line.text == "  [image]")
                .all(|line| line.image.is_none())
        );
        // A child's tool-result image must never be spliced into a real image key: it keeps
        // the bare caption with no reserved image rows, unlike a top-level tool image.
        assert_eq!(
            built
                .lines
                .iter()
                .filter(|line| line.text == "  [image]")
                .count(),
            1
        );
    }

    #[test]
    fn a_nested_tool_output_image_is_keyed_by_the_parent_output_record() {
        let (call_id, call, output) = tool_pair(
            1,
            2,
            view_image_call("shot.png"),
            image_result(vec![("image/png", "AAA")], Some("caption text")),
        );
        let expanded = HashSet::from([FoldId::Call(call_id)]);
        let built = build(&[call, output], &expanded, &no_agents());
        assert!(built.text.contains("caption text"));
        let image_lines: Vec<&TLine> = built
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
    }

    #[test]
    fn control_characters_are_not_drawn() {
        let assistant = user("hi\u{1b}[31mthere");
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: assistant,
        })];
        let built = build(&records, &HashSet::new(), &no_agents());
        assert!(!built.text.chars().any(|c| c.is_control() && c != '\n'));
    }

    #[test]
    fn live_text_and_reasoning_render_with_no_arrow_until_committed() {
        let mut lines = Vec::new();
        let mut text = String::new();
        let live = Live {
            text: "partial reply",
            reasoning: "thinking hard",
            calls: &[],
        };
        append_live(&mut lines, &mut text, &live, &HashSet::new());
        assert!(text.contains("partial reply"));
        assert!(text.contains("Thinking..."));
        assert!(lines.iter().any(|l| l.text == "⏵ Thinking..."));
    }

    #[test]
    fn a_live_call_has_no_arrow() {
        let mut lines = Vec::new();
        let mut text = String::new();
        let calls = [LiveCall {
            call: None,
            label: "Spawning agent".into(),
            agent: true,
        }];
        let live = Live {
            text: "",
            reasoning: "",
            calls: &calls,
        };
        append_live(&mut lines, &mut text, &live, &HashSet::new());
        assert_eq!(text, "Spawning agent");
        assert_eq!(lines[0].fold, None);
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
        let mut split = build(&records, &HashSet::new(), &no_agents());
        let live = Live {
            text: "delta",
            reasoning: "",
            calls: &[],
        };
        append_live(&mut split.lines, &mut split.text, &live, &HashSet::new());
        assert!(split.text.contains("delta"));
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
        let built = build(&records, &HashSet::new(), &no_agents());
        assert!(!built.text.contains(&payload));
        assert!(built.text.contains("[image]"));
    }

    #[test]
    fn highlight_chat_user_prefix_is_not_added() {
        let records = vec![record(LogBody::Message {
            turn: gakode_core::TurnId::new(),
            message: user("see `code` here"),
        })];
        let built = build(&records, &HashSet::new(), &no_agents());
        let line = built
            .lines
            .iter()
            .find(|line| line.text.contains("code"))
            .expect("expected the user line");
        assert_eq!(line.text, "see code here");
        match &line.paint {
            Paint::Marks(marks) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(&line.text[marks[0].0.clone()], "code");
            }
            other => panic!("expected marked paint, got {other:?}"),
        }
    }

    #[test]
    fn highlight_chat_expanded_diff_pairs_rows_with_lines() {
        let mut result = image_result(Vec::new(), None);
        result.display = Some(ToolDisplay::Diff {
            path: "a.rs".into(),
            unified: "+added\n-removed\n".into(),
        });
        let (call_id, call, output) = tool_pair(1, 2, edit_file_call("a.rs"), result);
        let expanded = HashSet::from([FoldId::Call(call_id)]);
        let built = build(&[call, output], &expanded, &no_agents());

        let expected = unified_rows("a.rs", &["+added".to_string(), "-removed".to_string()]);
        let added = built
            .lines
            .iter()
            .find(|line| line.text == "+added")
            .expect("expected the added diff line");
        let removed = built
            .lines
            .iter()
            .find(|line| line.text == "-removed")
            .expect("expected the removed diff line");
        assert_eq!(added.paint, Paint::Diff(expected[0].clone()));
        assert_eq!(removed.paint, Paint::Diff(expected[1].clone()));
        assert_ne!(expected[0].kind, expected[1].kind);
    }

    #[test]
    fn a_multi_line_command_keeps_a_one_line_header_and_opens_readably() {
        let call = shell_call("cat <<E\nhi\nE");
        let id = FoldId::Call(call.id.clone());
        let records = vec![assistant(vec![Part::ToolCall { call }])];
        let folded = build(&records, &HashSet::new(), &no_agents());
        assert_eq!(folded.text, "⏵ $ cat <<E …");

        let opened = build(&records, &HashSet::from([id]), &no_agents());
        assert!(
            opened.text.contains("$ cat <<E\nhi\nE"),
            "got: {}",
            opened.text
        );
        assert!(
            opened.lines.iter().all(|line| !line.text.contains('\n')),
            "no TLine may hold more than one source line: {:?}",
            opened
                .lines
                .iter()
                .map(|line| &line.text)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn call_body_never_puts_a_newline_inside_one_tline() {
        fn assert_no_newlines(lines: &[TLine], context: &str) {
            for line in lines {
                assert!(!line.text.contains('\n'), "{context}: {:?}", line.text);
            }
        }

        let generic = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "other__frobnicate".into(),
            args: serde_json::json!({ "note": "line one\nline two" }),
        };
        assert_no_newlines(&call_body(&generic, None, None, 3), "generic arguments");
        let output = ToolResult::text("out line 1\nout line 2");
        assert_no_newlines(
            &call_body(&generic, Some(&output), None, 3),
            "multi-line output",
        );

        let generic_key = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "other__frobnicate".into(),
            args: serde_json::json!({ "odd\nkey": "value" }),
        };
        assert_no_newlines(
            &call_body(&generic_key, None, None, 3),
            "argument name with an embedded newline",
        );

        let edit = edit_file_call("a.rs");
        let edit_result = ToolResult {
            status: ToolStatus::Ok,
            content: Vec::new(),
            display: Some(ToolDisplay::Diff {
                path: "a.rs".into(),
                unified: "+one\n+two\n".into(),
            }),
        };
        assert_no_newlines(
            &call_body(&edit, Some(&edit_result), None, 3),
            "file change",
        );

        let shell = shell_call("echo ok # note\nrm -rf ~/x");
        assert_no_newlines(&call_body(&shell, None, None, 3), "shell, pending");
        let shell_result = ToolResult::text("done");
        assert_no_newlines(
            &call_body(&shell, Some(&shell_result), None, 3),
            "shell, done",
        );

        let shell_dir = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__shell_command".into(),
            args: serde_json::json!({ "command": "ls", "working_directory": "/a\n/b" }),
        };
        assert_no_newlines(
            &call_body(&shell_dir, None, None, 3),
            "shell, multi-line working_directory",
        );

        let ask = ask_user_call("Proceed?");
        let answer = image_result(Vec::new(), Some("first line\nsecond line"));
        assert_no_newlines(&call_body(&ask, Some(&answer), None, 3), "question answer");

        let spawn = spawn_agent_call("explorer", "first line\nsecond line");
        assert_no_newlines(&call_body(&spawn, None, None, 3), "sub-agent task");
    }

    #[test]
    fn call_body_never_hides_an_argument_it_has_not_already_shown() {
        fn assert_every_argument_is_visible(
            call: &ToolCall,
            result: Option<&ToolResult>,
            preview: Option<&ToolDisplay>,
            context: &str,
        ) {
            let lines = call_body(call, result, preview, 3);
            let joined = lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let Some(map) = call.args.as_object() else {
                return;
            };
            for (key, value) in map {
                if value.is_null() {
                    continue;
                }
                let value_text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string);
                assert!(
                    joined.contains(value_text.as_str()),
                    "{context}: argument {key:?} ({value_text:?}) is missing from the body:\n{joined}"
                );
            }
        }

        let shell = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__shell_command".into(),
            args: serde_json::json!({
                "command": "sleep 100",
                "working_directory": "/tmp",
                "timeout": 5000,
                "background": "long build"
            }),
        };
        assert_every_argument_is_visible(&shell, None, None, "shell_command");

        let git = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__git".into(),
            args: serde_json::json!({
                "command": "git status",
                "operation": "status",
                "summary": "check status"
            }),
        };
        assert_every_argument_is_visible(&git, None, None, "git");

        let edit = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__edit_file".into(),
            args: serde_json::json!({
                "path": "a.rs",
                "original_content": "old line",
                "new_content": "new line",
                "all_occurrences": true
            }),
        };
        let edit_result = ToolResult {
            status: ToolStatus::Ok,
            content: Vec::new(),
            display: Some(ToolDisplay::Diff {
                path: "a.rs".into(),
                unified: "-old line\n+new line\n".into(),
            }),
        };
        assert_every_argument_is_visible(&edit, Some(&edit_result), None, "edit_file");

        let write = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__write_file".into(),
            args: serde_json::json!({ "path": "b.rs", "content": "brand new text" }),
        };
        let write_result = ToolResult {
            status: ToolStatus::Ok,
            content: Vec::new(),
            display: Some(ToolDisplay::Diff {
                path: "b.rs".into(),
                unified: "+brand new text\n".into(),
            }),
        };
        assert_every_argument_is_visible(&write, Some(&write_result), None, "write_file");

        let spawn = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "gakode__spawn_agent".into(),
            args: serde_json::json!({
                "agent": "explorer",
                "task": "investigate",
                "activity": "looking around",
                "chat_id": "c-123",
                "model": "anthropic/claude",
                "variant": "fast"
            }),
        };
        assert_every_argument_is_visible(&spawn, None, None, "spawn_agent");
    }

    #[test]
    fn invisible_characters_are_escaped_in_every_call_label_and_body() {
        const BAD: [char; 8] = [
            '\u{202E}',
            '\u{2066}',
            '\u{200B}',
            '\u{FEFF}',
            '\u{061C}',
            '\u{2028}',
            '\u{2029}',
            '\u{E0001}',
        ];
        const ESCAPES: [&str; 8] = [
            "<U+202E>",
            "<U+2066>",
            "<U+200B>",
            "<U+FEFF>",
            "<U+061C>",
            "<U+2028>",
            "<U+2029>",
            "<U+E0001>",
        ];
        let bad_run: String = BAD.iter().collect();

        fn assert_label_clean(text: &str, tones: &[(Range<usize>, Tone)], context: &str) {
            for bad in BAD {
                assert!(
                    !text.contains(bad),
                    "{context}: label kept a raw invisible character: {text:?}"
                );
            }
            for escape in ESCAPES {
                assert!(
                    text.contains(escape),
                    "{context}: label missing {escape}: {text:?}"
                );
            }
            for (range, _) in tones {
                assert!(
                    text.is_char_boundary(range.start) && text.is_char_boundary(range.end),
                    "{context}: tone range {range:?} is not on a char boundary in {text:?}"
                );
            }
        }

        fn assert_body_clean(lines: &[TLine], context: &str) {
            for line in lines {
                for bad in BAD {
                    assert!(
                        !line.text.contains(bad),
                        "{context}: body kept a raw invisible character: {:?}",
                        line.text
                    );
                }
                for (range, _) in &line.tones {
                    assert!(
                        line.text.is_char_boundary(range.start)
                            && line.text.is_char_boundary(range.end),
                        "{context}: tone range {range:?} is not on a char boundary in {:?}",
                        line.text
                    );
                }
            }
            let joined = lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            for escape in ESCAPES {
                assert!(
                    joined.contains(escape),
                    "{context}: body missing {escape} anywhere: {joined:?}"
                );
            }
        }

        let shell = shell_call(&format!("echo {bad_run}ok"));
        let (label, tones) = call_label(&shell, None, None);
        assert_label_clean(&label, &tones, "shell_command label");
        assert_body_clean(&call_body(&shell, None, None, 3), "shell_command body");

        let mcp = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: format!("otherserver__tool{bad_run}"),
            args: serde_json::json!({ "key": format!("val{bad_run}ue") }),
        };
        let (label, tones) = call_label(&mcp, None, None);
        assert_label_clean(&label, &tones, "mcp call label");
        assert_body_clean(&call_body(&mcp, None, None, 3), "mcp call body");

        let edit_path = format!("dir/{bad_run}file.rs");
        let edit = edit_file_call(&edit_path);
        let edit_result = ToolResult {
            status: ToolStatus::Ok,
            content: Vec::new(),
            display: Some(ToolDisplay::Diff {
                path: edit_path,
                unified: format!("+line with {bad_run} chars\n"),
            }),
        };
        let (label, tones) = call_label(&edit, Some(&edit_result), None);
        assert_label_clean(&label, &tones, "edit_file label");
        assert_body_clean(
            &call_body(&edit, Some(&edit_result), None, 3),
            "edit_file body",
        );

        let ask = ask_user_call(&format!("Proceed {bad_run}?"));
        let (label, tones) = call_label(&ask, None, None);
        assert_label_clean(&label, &tones, "ask_user question label");
        let answer = ToolResult::text(format!("yes {bad_run} sure"));
        assert_body_clean(
            &call_body(&ask, Some(&answer), None, 3),
            "ask_user answer body",
        );

        let spawn = spawn_agent_call("explorer", &format!("investigate {bad_run} now"));
        let (label, tones) = call_label(&spawn, None, None);
        assert_label_clean(&label, &tones, "sub-agent label");
        assert_body_clean(
            &call_body(&spawn, None, None, 3),
            "sub-agent task/output body",
        );

        let generic = ToolCall {
            id: CallId::new(),
            provider_id: "1".into(),
            name: "other__frobnicate".into(),
            args: serde_json::json!({}),
        };
        let output = ToolResult::text(format!("out {bad_run} line"));
        assert_body_clean(
            &call_body(&generic, Some(&output), None, 3),
            "generic tool output body",
        );
    }

    #[test]
    fn visible_prose_keeps_the_joiners_prose_needs_but_escapes_other_invisibles() {
        let text = "a\u{200C}b\u{200D}c\u{200E}d\u{200F}e\u{200B}f\u{2028}g\u{E0001}h";
        let out = visible_prose(text);
        for kept in ['\u{200C}', '\u{200D}', '\u{200E}', '\u{200F}'] {
            assert!(
                out.contains(kept),
                "visible_prose dropped {kept:?}: {out:?}"
            );
        }
        for (raw, escape) in [
            ('\u{200B}', "<U+200B>"),
            ('\u{2028}', "<U+2028>"),
            ('\u{E0001}', "<U+E0001>"),
        ] {
            assert!(
                !out.contains(raw),
                "visible_prose kept a raw {raw:?}: {out:?}"
            );
            assert!(
                out.contains(escape),
                "visible_prose missing {escape}: {out:?}"
            );
        }
    }

    #[test]
    fn notice_compaction_turn_failed_and_live_reasoning_text_is_escaped_for_prose() {
        let bad = "hi\u{200B}\u{2028}there";
        let kept = '\u{200D}';

        let notice = build(
            &[record(LogBody::Notice {
                text: format!("{bad}{kept}"),
            })],
            &HashSet::new(),
            &no_agents(),
        );
        assert!(notice.text.contains("<U+200B>") && notice.text.contains(kept));

        let compaction = build(
            &[record(LogBody::Compaction {
                summary: format!("{bad}{kept}"),
            })],
            &HashSet::new(),
            &no_agents(),
        );
        assert!(compaction.text.contains("<U+200B>") && compaction.text.contains(kept));

        let failed = build(
            &[record(LogBody::TurnFinished {
                turn: gakode_core::TurnId::new(),
                outcome: FinishKind::Failed,
                error: Some(format!("{bad}{kept}")),
            })],
            &HashSet::new(),
            &no_agents(),
        );
        assert!(failed.text.contains("<U+200B>") && failed.text.contains(kept));

        let mut lines = Vec::new();
        let reasoning = format!("{bad}{kept}");
        let live = Live {
            text: "",
            reasoning: &reasoning,
            calls: &[],
        };
        push_live_lines(&mut lines, &live, &HashSet::from([FoldId::LiveThought]));
        let joined = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("<U+200B>") && joined.contains(kept));
    }

    #[test]
    fn splice_images_ignores_text_that_merely_ends_in_the_image_caption() {
        let call = view_image_call("a.png");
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
                    result: image_result(vec![("image/png", "REAL")], Some("ok [image]")),
                }],
            },
        );
        let expanded = HashSet::from([FoldId::Call(call.id)]);
        let built = build(&[assistant, output], &expanded, &no_agents());

        let text_line = built
            .lines
            .iter()
            .find(|line| line.text == "  ok [image]")
            .expect("expected the plain output text line");
        assert!(
            text_line.image.is_none(),
            "text that merely ends in the caption must never be spliced"
        );
        let placeholder_line = built
            .lines
            .iter()
            .find(|line| line.text == "  [image]")
            .expect("expected the real placeholder line");
        assert!(
            placeholder_line.image.is_some(),
            "the real placeholder must still be resolved"
        );
    }

    #[test]
    fn a_child_after_an_interrupted_turn_is_failed_and_excludes_an_approval_wait() {
        let chat = ChatId::from("c-child");
        let turn = TurnId::new();
        let call = view_image_call("a.png");
        let pending_call = view_image_call("b.png");
        let task = "do it";

        let user_message = message_record_turn(0, 0, turn.clone(), user(task));
        let assistant = message_record_turn(
            1,
            0,
            turn.clone(),
            Message {
                role: Role::Assistant,
                parts: vec![
                    Part::ToolCall { call: call.clone() },
                    Part::ToolCall {
                        call: pending_call.clone(),
                    },
                ],
            },
        );
        let resolved = record_at(
            2,
            0,
            LogBody::AttentionResolved {
                id: gakode_core::AttentionId::new(),
                tool: None,
                decision: gakode_contracts::Decision::Allow,
            },
        );
        let output = message_record_turn(
            3,
            50,
            turn.clone(),
            Message {
                role: Role::User,
                parts: vec![Part::ToolOutput {
                    call_id: call.id.clone(),
                    provider_id: "1".into(),
                    result: image_result(Vec::new(), Some("ok")),
                }],
            },
        );
        let finished = record_at(
            4,
            0,
            LogBody::TurnFinished {
                turn,
                outcome: FinishKind::Interrupted,
                error: None,
            },
        );
        let child_records = vec![user_message, assistant, resolved, output, finished];

        let mut agents = SubAgents::default();
        agents.records.insert(chat.clone(), child_records);
        let spawn = spawn_agent_call("explorer", task);
        let (spawn_id, spawn_call, spawn_output) = tool_pair(
            10,
            11,
            spawn,
            ToolResult {
                status: ToolStatus::Ok,
                content: Vec::new(),
                display: Some(ToolDisplay::Agent { chat }),
            },
        );
        let expanded = HashSet::from([FoldId::Call(spawn_id), FoldId::Call(call.id.clone())]);
        let built = build(&[spawn_call, spawn_output], &expanded, &agents);

        let finished_line = label_line(&built, &call.id);
        assert_eq!(
            finished_line.status,
            Some(Status::Done(CallDone { ok: true, ms: None })),
            "an AttentionResolved between the call and its output must still hide the duration \
             in a child's own records"
        );

        let pending_line = built
            .lines
            .iter()
            .find(|line| line.fold == Some(FoldId::Call(pending_call.id.clone())))
            .expect("expected the pending call's label line");
        assert_eq!(
            pending_line.status,
            Some(Status::Done(CallDone {
                ok: false,
                ms: None
            })),
            "a call in a stopped child must not show as pending forever"
        );
    }
}
