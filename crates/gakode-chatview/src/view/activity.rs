//! Live marks, elapsed times, preparing lines and sub-agent tracking for the transcript.
//!
//! `Activity` holds everything that is known only live (running calls, preparing lines,
//! thinking time) plus what must survive a reset (agent chats, their progress, and finished
//! calls), so `ChatView::note` can paint a mark and a time on any fold line without baking
//! either into the line's text.

use std::collections::BTreeMap;

use gakode_contracts::{Message, Phase, ToolCall, own_tool, tool_label};
use gakode_tui::{format_duration, format_tokens};

use crate::transcript::{CallDone, LiveCall, Status, SubAgents, is_spawn_agent, visible};

use super::*;

const MARK_RUNNING: &str = "⏳";
const MARK_WAITING: &str = "🚧";
const MARK_DONE: &str = "✅";
const MARK_FAILED: &str = "❌";

fn is_task(name: &str) -> bool {
    own_tool(name) == Some("task")
}

/// A running/preparing label comes from the model (a shell command, an argument, ...) and is
/// painted raw, so it is sanitized and flattened to one line once here, not on every render.
fn one_line(text: &str) -> String {
    visible(text).replace(['\n', '\t'], " ")
}

struct RunningCall {
    label: String,
    agent: bool,
    /// A task call is hidden from the committed transcript unless it fails, so its live line
    /// is hidden too; `running_text` still reads it for the footer's progress text.
    task: bool,
    /// Filled by `tick`, since a live push carries no clock.
    started: Option<u64>,
}

struct PreparingCall {
    name: String,
    label: String,
    agent: bool,
    task: bool,
}

#[derive(Default)]
struct Thinking {
    start: Option<u64>,
    last: Option<u64>,
    live: bool,
}

#[derive(Clone, Copy, Default)]
struct AgentStat {
    steps: u32,
    context_used: Option<u64>,
    context_limit: Option<u64>,
}

#[derive(Clone, Copy)]
struct ToolDoneInfo {
    status: ToolStatus,
    duration_ms: u64,
}

#[derive(Default)]
pub(super) struct Activity {
    agents: SubAgents,
    /// Survives a reset: primed again by `AgentStarted`/`AgentProgress` on every (re)subscribe.
    agent_progress: BTreeMap<CallId, AgentStat>,
    tool_done: BTreeMap<CallId, ToolDoneInfo>,
    running: BTreeMap<CallId, RunningCall>,
    preparing: Vec<PreparingCall>,
    last_running: Option<CallId>,
    thinking: Thinking,
    thought_times: BTreeMap<(u64, usize), u64>,
}

impl Activity {
    /// Returns whether the set of live call lines changed, so the caller should rebuild the
    /// live suffix; a mark or time alone needs no rebuild, since `ChatView::note` reads this
    /// struct fresh on every render.
    pub fn live(&mut self, event: &LiveEvent) -> bool {
        match event {
            LiveEvent::TextDelta { .. } => {
                self.thinking.live = false;
                false
            }
            LiveEvent::ReasoningDelta { .. } => {
                if self.thinking.start.is_none() && self.thinking.last.is_none() {
                    self.thinking = Thinking {
                        live: true,
                        ..Thinking::default()
                    };
                }
                false
            }
            LiveEvent::ToolCallDelta { name, .. } if !name.is_empty() => {
                self.thinking.live = false;
                let call = ToolCall {
                    id: CallId::new(),
                    provider_id: String::new(),
                    name: name.clone(),
                    args: serde_json::json!({}),
                };
                let label = one_line(&tool_label(&call, Phase::Preparing));
                self.preparing.push(PreparingCall {
                    name: name.clone(),
                    label,
                    agent: is_spawn_agent(name),
                    task: is_task(name),
                });
                true
            }
            LiveEvent::ToolCallDelta { .. } => false,
            LiveEvent::StepReset => {
                self.thinking = Thinking::default();
                let changed = !self.preparing.is_empty();
                self.preparing.clear();
                changed
            }
            LiveEvent::ToolRunning { call, name, detail } => {
                self.thinking.live = false;
                if let Some(pos) = self.preparing.iter().position(|p| &p.name == name) {
                    self.preparing.remove(pos);
                }
                self.running.insert(
                    call.clone(),
                    RunningCall {
                        label: one_line(detail),
                        agent: is_spawn_agent(name),
                        task: is_task(name),
                        started: None,
                    },
                );
                self.last_running = Some(call.clone());
                true
            }
            LiveEvent::ToolProgress { call, text } => {
                if let Some(running) = self.running.get_mut(call) {
                    running.label = one_line(text);
                    self.last_running = Some(call.clone());
                    true
                } else {
                    false
                }
            }
            LiveEvent::ToolDone {
                call,
                status,
                duration_ms,
            } => {
                self.tool_done.insert(
                    call.clone(),
                    ToolDoneInfo {
                        status: *status,
                        duration_ms: *duration_ms,
                    },
                );
                false
            }
            LiveEvent::AgentStarted { call, chat } => {
                self.agents.chats.insert(call.clone(), chat.clone());
                false
            }
            LiveEvent::AgentProgress {
                call,
                steps,
                context_used,
                context_limit,
            } => {
                self.agent_progress.insert(
                    call.clone(),
                    AgentStat {
                        steps: *steps,
                        context_used: *context_used,
                        context_limit: *context_limit,
                    },
                );
                false
            }
            LiveEvent::RateLimit { .. } | LiveEvent::Queue { .. } => false,
        }
    }

    pub fn record(&mut self, record: &LogRecord) {
        match &record.body {
            LogBody::Message { message, .. } => {
                self.preparing.clear();
                self.finish_thinking(record.seq, message);
                for part in &message.parts {
                    if let Part::ToolOutput { call_id, .. } = part {
                        self.running.remove(call_id);
                        if self.last_running.as_ref() == Some(call_id) {
                            self.last_running = None;
                        }
                    }
                }
            }
            LogBody::TurnFinished { .. } => {
                self.running.clear();
                self.preparing.clear();
                self.last_running = None;
                self.thinking = Thinking::default();
            }
            _ => {}
        }
    }

    fn finish_thinking(&mut self, seq: u64, message: &Message) {
        let thinking = std::mem::take(&mut self.thinking);
        let (Some(start), Some(last)) = (thinking.start, thinking.last) else {
            return;
        };
        let Some(part) = message
            .parts
            .iter()
            .position(|p| matches!(p, Part::Reasoning { .. }))
        else {
            return;
        };
        self.thought_times
            .insert((seq, part), last.saturating_sub(start));
    }

    /// Keeps agent chats, their progress and finished calls: only what is live right now
    /// (running calls, preparing lines, the in-flight thought) is dropped.
    pub fn reset(&mut self) {
        self.running.clear();
        self.preparing.clear();
        self.last_running = None;
        self.thinking = Thinking::default();
    }

    pub fn tick(&mut self, now: u64) {
        for running in self.running.values_mut() {
            running.started.get_or_insert(now);
        }
        if self.thinking.live {
            self.thinking.start.get_or_insert(now);
            self.thinking.last = Some(now);
        }
    }

    pub fn agents(&self) -> &SubAgents {
        &self.agents
    }

    pub fn live_calls(&self, committed: impl Fn(&CallId) -> bool) -> Vec<LiveCall> {
        let mut calls: Vec<LiveCall> = self
            .preparing
            .iter()
            .filter(|p| !p.task)
            .map(|p| LiveCall {
                call: None,
                label: p.label.clone(),
                agent: p.agent,
            })
            .collect();
        for (id, running) in &self.running {
            if running.task || committed(id) {
                continue;
            }
            calls.push(LiveCall {
                call: Some(id.clone()),
                label: running.label.clone(),
                agent: running.agent,
            });
        }
        calls
    }

    /// The running call's label, for the footer's progress text; falls back to the most
    /// recent preparing line while no call has started yet.
    pub fn running_text(&self) -> Option<&str> {
        if let Some(call) = &self.last_running
            && let Some(running) = self.running.get(call)
        {
            return Some(running.label.as_str());
        }
        self.preparing.last().map(|p| p.label.as_str())
    }

    fn steps_note(&self, call: &CallId) -> Option<String> {
        let stat = self.agent_progress.get(call)?;
        let mut text = format!("{} steps", stat.steps);
        if let (Some(used), Some(limit)) = (stat.context_used, stat.context_limit) {
            text.push_str(&format!(
                ", {} / {}",
                format_tokens(used),
                format_tokens(limit)
            ));
        }
        Some(format!("({text})"))
    }

    fn chat_running(&self, chat: &ChatId, cx: &RenderCx) -> bool {
        cx.overview
            .chats
            .iter()
            .find(|c| &c.id == chat)
            .is_some_and(|c| {
                !matches!(
                    c.state,
                    ChatState::Idle | ChatState::Failed { .. } | ChatState::Interrupted
                )
            })
    }
}

pub(super) struct Note {
    pub steps: Option<String>,
    pub mark: Option<&'static str>,
    pub time: Option<String>,
}

impl ChatView {
    /// The steps/mark/time to paint after a fold line's label, or `None` for a line that
    /// carries no such note (plain text, a live thought, notices, ...).
    pub(super) fn note(&self, line: &TLine, cx: &RenderCx) -> Option<Note> {
        match &line.fold {
            Some(FoldId::Call(call)) => Some(self.note_for_call(call, line, cx)),
            Some(FoldId::Thought {
                chat: None,
                seq,
                part,
            }) => {
                let ms = self.activity.thought_times.get(&(*seq, *part))?;
                Some(Note {
                    steps: None,
                    mark: None,
                    time: Some(format_duration(*ms)),
                })
            }
            _ => None,
        }
    }

    fn note_for_call(&self, call: &CallId, line: &TLine, cx: &RenderCx) -> Note {
        // `view.rs`'s `prime_agent_chat` patches an already-committed line's `agent_chat`
        // directly as soon as `AgentStarted` arrives, so it is always current here.
        let agent_chat = line.agent_chat.clone();

        let steps = agent_chat
            .as_ref()
            .and_then(|_| self.activity.steps_note(call));

        if let Some(done) = self.activity.tool_done.get(call) {
            let mark = if done.status == ToolStatus::Ok {
                MARK_DONE
            } else {
                MARK_FAILED
            };
            return Note {
                steps,
                mark: Some(mark),
                time: Some(format_duration(done.duration_ms)),
            };
        }
        if let Some(Status::Done(CallDone { ok, ms })) = line.status {
            let mark = if ok { MARK_DONE } else { MARK_FAILED };
            return Note {
                steps,
                mark: Some(mark),
                time: ms.map(format_duration),
            };
        }
        if self.waits_for_approval(line, cx.overview) {
            return Note {
                steps,
                mark: Some(MARK_WAITING),
                time: None,
            };
        }

        let chat_active = match &agent_chat {
            Some(chat) => self.activity.chat_running(chat, cx),
            None => !matches!(
                self.summary.as_ref().map(|s| &s.state),
                None | Some(ChatState::Idle)
                    | Some(ChatState::Failed { .. })
                    | Some(ChatState::Interrupted)
            ),
        };
        let running = self.activity.running.contains_key(call) || chat_active;
        if running {
            let since = match line.status {
                Some(Status::Pending { since }) => Some(since),
                _ => None,
            };
            let started = self
                .activity
                .running
                .get(call)
                .and_then(|r| r.started)
                .or(since);
            let time = started.map(|start| format_duration(cx.now.saturating_sub(start)));
            return Note {
                steps,
                mark: Some(MARK_RUNNING),
                time,
            };
        }
        Note {
            steps,
            mark: Some(MARK_FAILED),
            time: None,
        }
    }

    /// Watches every chat behind an open sub-agent line, and unwatches one no longer open.
    /// Call after every transcript rebuild.
    pub(super) fn sync_agents(&mut self, cx: &mut Cx) {
        let mut open: Vec<ChatId> = self
            .tlines
            .iter()
            .filter(|line| matches!(line.fold, Some(FoldId::Call(_))))
            .filter(|line| {
                self.expanded
                    .contains(line.fold.as_ref().expect("filtered above"))
            })
            .filter_map(|line| line.agent_chat.clone())
            .collect();
        open.sort();
        open.dedup();

        let tracked: Vec<ChatId> = self.activity.agents.records.keys().cloned().collect();
        for chat in &open {
            if !self.activity.agents.records.contains_key(chat) {
                self.activity
                    .agents
                    .records
                    .insert(chat.clone(), Vec::new());
                cx.request(ClientRequest::ChatWatch { chat: chat.clone() });
            }
        }
        for chat in tracked {
            if !open.contains(&chat) {
                self.activity.agents.records.remove(&chat);
                cx.request(ClientRequest::ChatUnwatch { chat });
            }
        }
    }

    /// Unwatches every currently watched sub-agent chat, for example when the view closes.
    pub(super) fn close_agents(&mut self, cx: &mut Cx) {
        let watched: Vec<ChatId> = self.activity.agents.records.keys().cloned().collect();
        for chat in watched {
            cx.request(ClientRequest::ChatUnwatch { chat });
        }
        self.activity.agents.records.clear();
    }

    /// Applies a push from a watched sub-agent's chat. Returns whether the transcript should
    /// be rebuilt: a `Record` or `Reset` changes the child's blocks, but the child's own live
    /// events are not shown, since a sub-agent's partial text is never streamed.
    pub(super) fn child_push(&mut self, chat: &ChatId, item: &ChatPush) -> bool {
        let Some(records) = self.activity.agents.records.get_mut(chat) else {
            return false;
        };
        match item {
            ChatPush::Record { record } => {
                records.push(record.clone());
                true
            }
            ChatPush::Reset { snapshot } => {
                *records = snapshot.records.clone();
                true
            }
            ChatPush::Live { .. } => false,
        }
    }
}

/// Total display width `paint_note` needs: one space before each present part.
pub(super) fn note_width(note: &Note) -> u16 {
    let mut width = 0u16;
    if let Some(steps) = &note.steps {
        width += 1 + Span::raw(steps.as_str()).width() as u16;
    }
    if let Some(mark) = note.mark {
        width += 1 + Span::raw(mark).width() as u16;
    }
    if let Some(time) = &note.time {
        width += 1 + Span::raw(time.as_str()).width() as u16;
    }
    width
}

pub(super) fn paint_note(note: &Note, x: u16, y: u16, width: u16, buf: &mut Buffer, theme: &Theme) {
    let note_style = Style::default()
        .fg(theme.comment)
        .add_modifier(Modifier::ITALIC);
    let end = x.saturating_add(width);
    let mut cursor = x;
    for (text, style) in [
        (note.steps.as_deref(), note_style),
        (note.mark, Style::default()),
        (note.time.as_deref(), note_style),
    ] {
        let Some(text) = text else { continue };
        if cursor >= end {
            break;
        }
        let (next, _) = buf.set_stringn(cursor, y, " ", (end - cursor) as usize, style);
        cursor = next;
        if cursor >= end {
            break;
        }
        let (next, _) = buf.set_stringn(cursor, y, text, (end - cursor) as usize, style);
        cursor = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::Role;
    use gakode_core::TurnId;

    /// `Harness` only exposes a `Box<dyn View>`, with no way back to `ChatView` or a `Cx` to
    /// drive the public `push` method, so this drives `child_push` and `committed_rebuilds`
    /// directly, mirroring `push`'s own `if self.child_push(..) { self.rebuild_transcript() }`.
    #[test]
    fn a_childs_live_delta_skips_a_rebuild_but_its_record_does_not() {
        let chat = ChatId::from("c-child-live");
        let child = ChatId::from("c-child-live-sub");
        let mut view = ChatView::new(chat);
        view.activity
            .agents
            .records
            .insert(child.clone(), Vec::new());

        let baseline = view.committed_rebuilds();
        let rebuilt = view.child_push(
            &child,
            &ChatPush::Live {
                event: LiveEvent::TextDelta {
                    text: "should not appear".into(),
                },
            },
        );
        assert!(!rebuilt, "a child's live delta must not ask for a rebuild");
        if rebuilt {
            view.rebuild_transcript();
        }
        assert_eq!(
            view.committed_rebuilds(),
            baseline,
            "a child's live delta must not change the rebuild count"
        );

        let record = LogRecord {
            v: 1,
            seq: 1,
            at: 0,
            body: LogBody::Message {
                turn: TurnId::new(),
                message: Message {
                    role: Role::Assistant,
                    parts: vec![Part::Text { text: "hi".into() }],
                },
            },
        };
        let rebuilt = view.child_push(&child, &ChatPush::Record { record });
        assert!(rebuilt, "a child's committed record must ask for a rebuild");
        if rebuilt {
            view.rebuild_transcript();
        }
        assert_eq!(
            view.committed_rebuilds(),
            baseline + 1,
            "a child's committed record must change the rebuild count by exactly one"
        );
    }
}
