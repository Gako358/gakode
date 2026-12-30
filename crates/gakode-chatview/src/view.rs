use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};

use gakode_contracts::{
    AgentMode, AttentionBody, AttentionItem, ChatChange, ChatPush, ChatSnapshot, ChatState,
    ChatSummary, ClientRequest, ClientResponse, ClientResult, Decision, LiveEvent, LogBody,
    LogRecord, NewChat, NoticeLevel, Part, Push, QuestionOption, ServiceError, TermKind, TermOpen,
    ToolContent, ToolDisplay, ToolStatus,
};
use gakode_core::{AttentionId, CallId, ChatId, InputEvent, Key, KeyCode, Mods, ProjectId, TermId};
use gakode_tui::{
    Action, Capture, Cx, Handled, PickItem, Place, RenderCx, Theme, Then, View, ViewSpec,
};
use gakode_vim::{Access, Pos, TextBuffer, VimEvent, VimMode};

use crate::attachment;
use crate::attention::{AttentionState, QuestionState};
use crate::keys::{ctrl_only, no_ctrl_alt_logo, no_mods};
use crate::prompt::Prompt;
use crate::transcript::{self, LineKind, TLine};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Bracket(char),
    G,
}

struct RunningInfo {
    name: String,
    detail: String,
}

pub struct ChatView {
    chat: ChatId,
    project: Option<ProjectId>,
    summary: Option<ChatSummary>,
    snapshot: Option<ChatSnapshot>,
    more_before: Option<u64>,
    live_text: String,
    live_reasoning: String,
    running: BTreeMap<CallId, RunningInfo>,
    expanded: HashSet<CallId>,
    transcript: TextBuffer,
    tlines: Vec<TLine>,
    committed_line_count: usize,
    joined_text: String,
    committed_text_boundary: usize,
    transcript_top: usize,
    pending: Option<Pending>,
    editing: bool,
    prompt: Prompt,
    attention_state: AttentionState,
    attention_state_for: Option<AttentionId>,
    pending_edit_path: Option<PathBuf>,
    pending_edit_tag: Option<u64>,
    pending_edit_term: Option<(TermId, PathBuf)>,
    pending_profile: Option<(u64, String)>,
    pending_add_file: Option<(u64, String)>,
    watch_tag: Option<u64>,
    history_tag: Option<u64>,
    cols: u16,
    transcript_rows: u16,
    prompt_rows: u16,
    #[cfg(test)]
    committed_rebuilds: usize,
}

impl ChatView {
    pub fn new(chat: ChatId) -> Self {
        Self {
            chat,
            project: None,
            summary: None,
            snapshot: None,
            more_before: None,
            live_text: String::new(),
            live_reasoning: String::new(),
            running: BTreeMap::new(),
            expanded: HashSet::new(),
            transcript: TextBuffer::new(Access::ReadOnly),
            tlines: Vec::new(),
            committed_line_count: 0,
            joined_text: String::new(),
            committed_text_boundary: 0,
            transcript_top: 0,
            pending: None,
            editing: false,
            prompt: Prompt::new(),
            attention_state: AttentionState::new(),
            attention_state_for: None,
            pending_edit_path: None,
            pending_edit_tag: None,
            pending_edit_term: None,
            pending_profile: None,
            pending_add_file: None,
            watch_tag: None,
            history_tag: None,
            cols: 80,
            transcript_rows: 20,
            prompt_rows: 3,
            #[cfg(test)]
            committed_rebuilds: 0,
        }
    }

    /// An attention item belongs here either directly, or because this is the root chat of the
    /// sub-agent chat it was raised in (IF-07: approvals and questions surface in the root chat).
    fn matches_chat(&self, item: &AttentionItem) -> bool {
        item.chat == self.chat || item.root_chat == self.chat
    }

    fn current_attention<'a>(&self, cx: &'a Cx) -> Option<&'a AttentionItem> {
        cx.overview()
            .attention
            .iter()
            .filter(|item| self.matches_chat(item))
            .min_by_key(|item| item.at)
    }

    fn current_attention_owned(&self, cx: &RenderCx) -> Option<AttentionItem> {
        cx.overview
            .attention
            .iter()
            .filter(|item| self.matches_chat(item))
            .min_by_key(|item| item.at)
            .cloned()
    }

    fn pending_count(&self, cx: &RenderCx) -> usize {
        cx.overview
            .attention
            .iter()
            .filter(|item| self.matches_chat(item))
            .count()
    }

    fn project_root(&self, cx: &Cx) -> PathBuf {
        cx.overview()
            .projects
            .iter()
            .find(|p| Some(&p.id) == self.project.as_ref())
            .map(|p| p.root.clone())
            .unwrap_or_default()
    }

    fn apply_area(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        let (transcript_rows, prompt_rows) = layout_heights_without_attention(rows);
        self.transcript_rows = transcript_rows;
        self.prompt_rows = prompt_rows;
        self.transcript.set_width(cols);
        self.prompt.buffer.set_width(cols);
        self.sync_transcript_view();
    }

    /// Mirrors gakode-vim's own `top_line` tracking (see `TextBuffer::handle`'s doc comment):
    /// the buffer's copy is private, so the view keeps an identical one from `cursor()` and the
    /// same `page` used for every `handle()` call, applying the same minimal-scroll rule.
    fn sync_transcript_view(&mut self) {
        let page = self.transcript_rows.max(1) as usize;
        let line = self.transcript.cursor().line;
        if line < self.transcript_top {
            self.transcript_top = line;
        } else if line >= self.transcript_top + page {
            self.transcript_top = line + 1 - page;
        }
        self.transcript_top = self.transcript_top.min(self.tlines.len().saturating_sub(1));
    }

    fn rebuild_transcript(&mut self) {
        let was_at_bottom = self.transcript.cursor().line + 1 >= self.tlines.len().max(1);
        let old_cursor = self.transcript.cursor();
        let records: &[LogRecord] = self
            .snapshot
            .as_ref()
            .map(|s| s.records.as_slice())
            .unwrap_or(&[]);
        let built = transcript::build(records, "", "", &self.expanded);
        self.committed_line_count = built.lines.len();
        self.joined_text = built.text;
        self.committed_text_boundary = self.joined_text.len();
        self.tlines = built.lines;
        #[cfg(test)]
        {
            self.committed_rebuilds += 1;
        }
        self.finish_transcript_refresh(was_at_bottom, old_cursor);
    }

    fn refresh_live_suffix(&mut self) {
        let old_cursor = self.transcript.cursor();
        let was_at_bottom = old_cursor.line + 1 >= self.tlines.len().max(1);
        self.tlines.truncate(self.committed_line_count);
        self.joined_text.truncate(self.committed_text_boundary);
        self.finish_transcript_refresh(was_at_bottom, old_cursor);
    }

    fn finish_transcript_refresh(&mut self, was_at_bottom: bool, old_cursor: Pos) {
        transcript::append_live_lines(
            &mut self.tlines,
            &mut self.joined_text,
            &self.live_text,
            &self.live_reasoning,
        );
        for (call, info) in &self.running {
            let line = format!("⏵ {} {}", info.name, gakode_core::sanitize(&info.detail));
            transcript::push_text_line(
                &mut self.tlines,
                &mut self.joined_text,
                TLine {
                    text: line,
                    call: Some(call.clone()),
                    path: None,
                    agent_chat: None,
                    message_start: true,
                    kind: LineKind::ToolFold,
                },
            );
        }

        self.transcript.set_text(&self.joined_text);
        let max_line = self.tlines.len().saturating_sub(1);
        let line = if was_at_bottom {
            max_line
        } else {
            old_cursor.line.min(max_line)
        };
        self.transcript.set_cursor(Pos { line, col: 0 });
        self.sync_transcript_view();
    }

    fn apply_history(&mut self, records: Vec<LogRecord>) {
        if records.is_empty() {
            self.more_before = None;
            return;
        }
        self.more_before = records.first().map(|r| r.at);
        if let Some(snapshot) = &mut self.snapshot {
            let mut combined = records;
            combined.append(&mut snapshot.records);
            snapshot.records = combined;
        }
        self.rebuild_transcript();
    }

    fn apply_record_push(&mut self, record: &LogRecord) {
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.records.push(record.clone());
        }
        if let LogBody::Message { message, .. } = &record.body {
            for part in &message.parts {
                if let Part::ToolOutput { call_id, .. } = part {
                    self.running.remove(call_id);
                }
            }
        }
        if matches!(record.body, LogBody::Message { .. }) {
            self.live_text.clear();
            self.live_reasoning.clear();
        }
        if matches!(
            record.body,
            LogBody::TurnStarted { .. } | LogBody::Changed { .. }
        ) {
            self.refresh_live_suffix();
        } else {
            self.rebuild_transcript();
        }
    }

    fn apply_live_push(&mut self, event: &LiveEvent) {
        match event {
            LiveEvent::TextDelta { text } => self.live_text.push_str(text),
            LiveEvent::ReasoningDelta { text } => self.live_reasoning.push_str(text),
            LiveEvent::StepReset => {
                self.live_text.clear();
                self.live_reasoning.clear();
            }
            LiveEvent::ToolRunning { call, name, detail } => {
                self.running.insert(
                    call.clone(),
                    RunningInfo {
                        name: name.clone(),
                        detail: detail.clone(),
                    },
                );
            }
            LiveEvent::ToolProgress { call, text } => {
                if let Some(info) = self.running.get_mut(call) {
                    info.detail = text.clone();
                }
            }
            _ => {}
        }
        self.refresh_live_suffix();
    }

    fn maybe_load_more_history(&mut self, cx: &mut Cx) {
        if self.history_tag.is_some() || self.transcript.cursor().line != 0 {
            return;
        }
        let Some(before) = self.more_before else {
            return;
        };
        self.history_tag = Some(cx.request(ClientRequest::ChatHistory {
            chat: self.chat.clone(),
            before,
        }));
    }

    fn decide(&mut self, cx: &mut Cx, id: &AttentionId, decision: Decision) {
        cx.request(ClientRequest::Decide {
            id: id.clone(),
            decision,
        });
    }

    fn approve_all(&mut self, cx: &mut Cx) {
        let ids: Vec<AttentionId> = cx
            .overview()
            .attention
            .iter()
            .filter(|item| {
                self.matches_chat(item) && matches!(item.body, AttentionBody::Approval { .. })
            })
            .map(|item| item.id.clone())
            .collect();
        for id in ids {
            self.decide(cx, &id, Decision::Allow);
        }
    }

    fn decide_first(&mut self, cx: &mut Cx, decision: Decision) {
        if let Some(id) = self.current_attention(cx).map(|item| item.id.clone()) {
            self.decide(cx, &id, decision);
        }
    }

    /// Resets to match a newly-shown item; a free-text-only question (no options) starts
    /// directly in Freeform, since there is nothing to select from.
    fn sync_attention_state(&mut self, item: &AttentionItem) {
        if self.attention_state_for.as_ref() == Some(&item.id) {
            return;
        }
        self.attention_state_for = Some(item.id.clone());
        match &item.body {
            AttentionBody::Question {
                options,
                allow_freeform,
                ..
            } if options.is_empty() && *allow_freeform => {
                self.attention_state.question = QuestionState::Freeform {
                    text: String::new(),
                };
            }
            _ => self.attention_state.reset(),
        }
    }

    fn stop_turn(&mut self, cx: &mut Cx) {
        cx.act(Action::Request {
            req: ClientRequest::ChatCancel {
                chat: self.chat.clone(),
            },
            then: Then::Nothing,
        });
    }

    fn rename(&mut self, cx: &mut Cx) {
        let chat = self.chat.clone();
        let initial = self
            .summary
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_default();
        cx.act(Action::Prompt {
            label: "Rename chat".into(),
            initial,
            run: Box::new(move |title| {
                vec![Action::Request {
                    req: ClientRequest::ChatUpdate {
                        chat: chat.clone(),
                        change: ChatChange::Title { title },
                    },
                    then: Then::Nothing,
                }]
            }),
        });
    }

    fn delete(&mut self, cx: &mut Cx, and_new: bool) {
        cx.act(Action::Confirm {
            text: "Delete this chat?".into(),
            yes: delete_actions(self.chat.clone(), self.project.clone(), and_new),
        });
    }

    fn pick_profile(&mut self, cx: &mut Cx) {
        let items = cx
            .catalog()
            .profiles
            .iter()
            .map(|profile| {
                let profile = profile.clone();
                PickItem {
                    label: profile.clone(),
                    detail: String::new(),
                    // Routed through message() (not a direct Action::Request) so a response of
                    // ServiceError::EngineChange can be caught and turned into a new-chat offer.
                    actions: vec![Action::Message {
                        value: serde_json::json!({ "set_profile": profile }),
                    }],
                }
            })
            .collect();
        cx.act(Action::Pick {
            title: "Profile".into(),
            items,
        });
    }

    fn pick_agent(&mut self, cx: &mut Cx) {
        let chat = self.chat.clone();
        let items = cx
            .catalog()
            .agents
            .iter()
            .filter(|agent| agent.mode == AgentMode::Primary)
            .map(|agent| {
                let chat = chat.clone();
                let agent_name = agent.name.clone();
                PickItem {
                    label: agent.name.clone(),
                    detail: agent.description.clone(),
                    actions: vec![Action::Request {
                        req: ClientRequest::ChatUpdate {
                            chat,
                            change: ChatChange::Agent { agent: agent_name },
                        },
                        then: Then::Nothing,
                    }],
                }
            })
            .collect();
        cx.act(Action::Pick {
            title: "Agent".into(),
            items,
        });
    }

    fn next_agent(&mut self, cx: &mut Cx) {
        let Some(summary) = &self.summary else {
            return;
        };
        let names: Vec<String> = cx
            .catalog()
            .agents
            .iter()
            .filter(|agent| agent.mode == AgentMode::Primary)
            .map(|agent| agent.name.clone())
            .collect();
        if names.is_empty() {
            return;
        }
        let idx = names
            .iter()
            .position(|name| name == &summary.agent)
            .unwrap_or(0);
        let next = names[(idx + 1) % names.len()].clone();
        cx.act(Action::Request {
            req: ClientRequest::ChatUpdate {
                chat: self.chat.clone(),
                change: ChatChange::Agent { agent: next },
            },
            then: Then::Nothing,
        });
    }

    fn toggle_auto_edit(&mut self, cx: &mut Cx) {
        let Some(summary) = &self.summary else {
            return;
        };
        let on = !summary.auto_edit;
        let jailed = cx
            .overview()
            .projects
            .iter()
            .find(|p| Some(&p.id) == self.project.as_ref())
            .map(|p| p.jailed)
            .unwrap_or(true);
        cx.act(auto_edit_action(self.chat.clone(), on, jailed));
    }

    fn add_file(&mut self, cx: &mut Cx) {
        cx.act(Action::Prompt {
            label: "Add file to prompt".into(),
            initial: String::new(),
            run: Box::new(|path| {
                vec![Action::Message {
                    value: serde_json::json!({ "add_file": path }),
                }]
            }),
        });
    }

    /// D-13: project text comes through the worker, never `std::fs` in the client.
    fn request_add_file(&mut self, cx: &mut Cx, path: String) {
        let Some(project) = self.project.clone() else {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "no project for this chat".into(),
            });
            return;
        };
        let tag = cx.request(ClientRequest::ProjectTool {
            project,
            tool: "gakode__read_file".into(),
            args: serde_json::json!({ "path": path }),
        });
        self.pending_add_file = Some((tag, path));
    }

    fn show_command_completions(&mut self, cx: &mut Cx) {
        let text = self.prompt.buffer.text();
        let Some(typed) = text.strip_prefix('/') else {
            return;
        };
        let typed = typed.to_string();
        let items: Vec<PickItem> = cx
            .catalog()
            .commands
            .iter()
            .filter(|c| c.name.starts_with(&typed))
            .map(|c| PickItem {
                label: format!("/{}", c.name),
                detail: c.description.clone(),
                actions: vec![Action::Message {
                    value: serde_json::json!({ "set_prompt_text": format!("/{} ", c.name) }),
                }],
            })
            .collect();
        if items.is_empty() {
            return;
        }
        cx.act(Action::Pick {
            title: "Commands".into(),
            items,
        });
    }

    fn send_prompt(&mut self, cx: &mut Cx) {
        let mut parts = Vec::new();
        if let Some(image) = self.prompt.pending_image.take() {
            match std::fs::read(&image.path) {
                Ok(data) => parts.push(Part::Image {
                    media_type: image.media_type.to_string(),
                    data: attachment::base64_encode(&data),
                }),
                Err(_) => cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: format!("could not read {}", image.path),
                }),
            }
        }
        let text = self.prompt.buffer.text();
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            parts.push(Part::Text {
                text: trimmed.to_string(),
            });
        }
        if parts.is_empty() {
            return;
        }
        cx.act(Action::Request {
            req: ClientRequest::ChatSend {
                chat: self.chat.clone(),
                input: parts,
            },
            then: Then::Nothing,
        });
        self.prompt.buffer.set_text("");
    }

    fn edit_in_neovim(&mut self, cx: &mut Cx) {
        let path = std::env::temp_dir().join(format!("gakode-prompt-{}.md", self.chat.as_str()));
        if std::fs::write(&path, self.prompt.buffer.text()).is_err() {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "could not open editor".into(),
            });
            return;
        }
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        let cwd = self.project_root(cx);
        let tag = cx.request(ClientRequest::TermOpen {
            open: TermOpen {
                project: self.project.clone(),
                cwd,
                kind: TermKind::Editor {
                    path: Some(path.clone()),
                    line: None,
                },
                title: Some("prompt".into()),
                cols: 80,
                rows: 24,
            },
        });
        self.pending_edit_path = Some(path);
        self.pending_edit_tag = Some(tag);
    }

    fn open_file_under_cursor(&mut self, cx: &mut Cx) {
        let line = self.transcript.cursor().line;
        let Some(path) = self.tlines.get(line).and_then(|l| l.path.clone()) else {
            return;
        };
        let cwd = self.project_root(cx);
        cx.act(Action::Request {
            req: ClientRequest::TermOpen {
                open: TermOpen {
                    project: self.project.clone(),
                    cwd,
                    kind: TermKind::Editor {
                        path: Some(PathBuf::from(path)),
                        line: None,
                    },
                    title: None,
                    cols: 80,
                    rows: 24,
                },
            },
            then: Then::Open {
                place: Place::Split,
            },
        });
    }

    fn open_sub_agent_chat_under_cursor(&mut self, cx: &mut Cx) -> bool {
        let line = self.transcript.cursor().line;
        let Some(chat) = self.tlines.get(line).and_then(|l| l.agent_chat.clone()) else {
            return false;
        };
        cx.act(Action::Open {
            spec: ViewSpec::chat(&chat),
            place: Place::Split,
        });
        true
    }

    fn toggle_fold(&mut self) {
        let line = self.transcript.cursor().line;
        if let Some(call) = self.tlines.get(line).and_then(|l| l.call.clone()) {
            if !self.expanded.remove(&call) {
                self.expanded.insert(call);
            }
            self.rebuild_transcript();
        }
    }

    fn jump_message(&mut self, forward: bool) {
        let cursor = self.transcript.cursor().line;
        let starts: Vec<usize> = self
            .tlines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.message_start)
            .map(|(i, _)| i)
            .collect();
        let target = if forward {
            starts.iter().find(|&&i| i > cursor).copied()
        } else {
            starts.iter().rev().find(|&&i| i < cursor).copied()
        };
        if let Some(target) = target {
            self.transcript.set_cursor(Pos {
                line: target,
                col: 0,
            });
        }
    }

    fn handle_transcript_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        let handled = self.dispatch_transcript_key(key, cx);
        self.sync_transcript_view();
        self.maybe_load_more_history(cx);
        handled
    }

    // ]] / [[ / gx are owned entirely by this view: their first key is never forwarded to the
    // (read-only) buffer, so no pending state is left there for the buffer to interpret later.
    // A bare "g" is replayed into the buffer only once we know it is not completing "gx", so
    // the buffer's own gg/gj/gk motions still work.
    fn dispatch_transcript_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if !no_mods(&key.mods) {
            self.pending = None;
            return self.forward_to_buffer(key);
        }
        if let Some(pending) = self.pending.take() {
            match pending {
                Pending::G => return self.resume_g_sequence(key, cx),
                Pending::Bracket(open) => {
                    let code = key.code;
                    match (open, code) {
                        (']', KeyCode::Char(']')) => {
                            self.jump_message(true);
                            return Handled::Yes;
                        }
                        ('[', KeyCode::Char('[')) => {
                            self.jump_message(false);
                            return Handled::Yes;
                        }
                        _ => {}
                    }
                }
            }
        }
        match &key.code {
            KeyCode::Tab => {
                self.toggle_fold();
                Handled::Yes
            }
            KeyCode::Char(']') => {
                self.pending = Some(Pending::Bracket(']'));
                Handled::Yes
            }
            KeyCode::Char('[') => {
                self.pending = Some(Pending::Bracket('['));
                Handled::Yes
            }
            KeyCode::Char('g') => {
                self.pending = Some(Pending::G);
                Handled::Yes
            }
            KeyCode::Char('i') => {
                self.editing = true;
                self.prompt.buffer.handle(
                    Key {
                        code: KeyCode::Char('i'),
                        mods: Mods::default(),
                    },
                    self.prompt_rows,
                );
                Handled::Yes
            }
            KeyCode::Enter => {
                if self.open_sub_agent_chat_under_cursor(cx) {
                    Handled::Yes
                } else {
                    self.forward_to_buffer(key)
                }
            }
            _ => self.forward_to_buffer(key),
        }
    }

    fn resume_g_sequence(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if matches!(key.code, KeyCode::Char('x')) {
            self.open_file_under_cursor(cx);
            return Handled::Yes;
        }
        let g = Key {
            code: KeyCode::Char('g'),
            mods: Mods::default(),
        };
        let _ = self.transcript.handle(g, self.transcript_rows);
        self.forward_to_buffer(key)
    }

    fn forward_to_buffer(&mut self, key: Key) -> Handled {
        match self.transcript.handle(key, self.transcript_rows) {
            VimEvent::Unhandled { .. } => Handled::No,
            _ => Handled::Yes,
        }
    }

    fn handle_prompt_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if ctrl_only(&key.mods) {
            match &key.code {
                KeyCode::Enter => {
                    self.send_prompt(cx);
                    return Handled::Yes;
                }
                KeyCode::Char('c') => {
                    if self.prompt.pending_ctrl_c {
                        self.prompt.pending_ctrl_c = false;
                        self.stop_turn(cx);
                    } else {
                        self.prompt.pending_ctrl_c = true;
                    }
                    return Handled::Yes;
                }
                KeyCode::Char('x') => {
                    self.prompt.pending_ctrl_x = true;
                    return Handled::Yes;
                }
                KeyCode::Char('e') if self.prompt.pending_ctrl_x => {
                    self.prompt.pending_ctrl_x = false;
                    self.edit_in_neovim(cx);
                    return Handled::Yes;
                }
                _ => {}
            }
        }
        self.prompt.pending_ctrl_c = false;
        self.prompt.pending_ctrl_x = false;
        if matches!(&key.code, KeyCode::Esc) && self.prompt.buffer.mode() == VimMode::Normal {
            self.editing = false;
            return Handled::Yes;
        }
        if matches!(&key.code, KeyCode::Tab)
            && no_mods(&key.mods)
            && self.prompt.buffer.text().starts_with('/')
        {
            self.show_command_completions(cx);
            return Handled::Yes;
        }
        match self.prompt.buffer.handle(key, self.prompt_rows) {
            VimEvent::Submit => {
                self.send_prompt(cx);
                Handled::Yes
            }
            VimEvent::Yank { text } => {
                cx.act(Action::Clipboard { text });
                Handled::Yes
            }
            VimEvent::Unhandled { .. } => Handled::No,
            _ => Handled::Yes,
        }
    }

    fn handle_attention_key(
        &mut self,
        item: &AttentionItem,
        key: &Key,
        cx: &mut Cx,
    ) -> Option<Handled> {
        match &item.body {
            // Uppercase letters already carry their case in KeyCode::Char, so only ctrl/alt/logo
            // are rejected here; a terminal may or may not also report shift for them.
            AttentionBody::Approval { .. } if no_ctrl_alt_logo(&key.mods) => match &key.code {
                KeyCode::Char('y') => {
                    self.decide(cx, &item.id, Decision::Allow);
                    Some(Handled::Yes)
                }
                KeyCode::Char('Y') => {
                    self.decide(cx, &item.id, Decision::AllowAndRemember);
                    Some(Handled::Yes)
                }
                KeyCode::Char('A') => {
                    self.approve_all(cx);
                    Some(Handled::Yes)
                }
                KeyCode::Char('n') | KeyCode::Char('d') => {
                    self.decide(cx, &item.id, Decision::Deny { reason: None });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            AttentionBody::Question {
                options,
                allow_freeform,
                ..
            } => self.handle_question_key(&item.id, options, *allow_freeform, key, cx),
            _ => None,
        }
    }

    fn handle_question_key(
        &mut self,
        id: &AttentionId,
        options: &[QuestionOption],
        allow_freeform: bool,
        key: &Key,
        cx: &mut Cx,
    ) -> Option<Handled> {
        match &mut self.attention_state.question {
            QuestionState::Freeform { text } => match key.code {
                KeyCode::Char(c) if no_ctrl_alt_logo(&key.mods) => {
                    text.push(c);
                    Some(Handled::Yes)
                }
                KeyCode::Backspace => {
                    text.pop();
                    Some(Handled::Yes)
                }
                KeyCode::Esc => {
                    self.attention_state.reset();
                    Some(Handled::Yes)
                }
                KeyCode::Enter => {
                    let answer = text.clone();
                    self.attention_state.reset();
                    self.decide(cx, id, Decision::Answer { text: answer });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            QuestionState::Options { selected } if no_ctrl_alt_logo(&key.mods) => match &key.code {
                KeyCode::Char('j') | KeyCode::Down => {
                    *selected = (*selected + 1).min(options.len().saturating_sub(1));
                    Some(Handled::Yes)
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    Some(Handled::Yes)
                }
                KeyCode::Char('/') | KeyCode::Char('i') if allow_freeform => {
                    self.attention_state.question = QuestionState::Freeform {
                        text: String::new(),
                    };
                    Some(Handled::Yes)
                }
                KeyCode::Enter if !options.is_empty() => {
                    let answer = options
                        .get(*selected)
                        .map(|o| o.label.clone())
                        .unwrap_or_default();
                    self.attention_state.reset();
                    self.decide(cx, id, Decision::Answer { text: answer });
                    Some(Handled::Yes)
                }
                _ => None,
            },
            QuestionState::Options { .. } => None,
        }
    }

    fn handle_key(&mut self, key: Key, cx: &mut Cx) -> Handled {
        if self.editing {
            return self.handle_prompt_key(key, cx);
        }
        if let Some(item) = self.current_attention(cx).cloned() {
            self.sync_attention_state(&item);
            if let Some(handled) = self.handle_attention_key(&item, &key, cx) {
                return handled;
            }
        }
        self.handle_transcript_key(key, cx)
    }

    fn render_header(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let mut spans = Vec::new();
        if let Some(summary) = &self.summary {
            spans.push(Span::styled(
                format!(
                    "{}  {}/{}  ",
                    gakode_core::sanitize(&summary.title),
                    summary.agent,
                    summary.profile
                ),
                Style::default().fg(theme.fg),
            ));
            spans.push(Span::styled(
                state_label(&summary.state),
                Style::default().fg(state_color(&summary.state, theme)),
            ));
            if summary.auto_edit {
                spans.push(Span::raw("  "));
                spans.push(Span::styled("EDITS", Style::default().fg(theme.cyan)));
            }
            if summary.queued > 0 {
                spans.push(Span::styled(
                    format!("  queued {}", summary.queued),
                    Style::default().fg(theme.muted),
                ));
            }
            let tokens = summary.usage.input + summary.usage.output;
            if tokens > 0 {
                spans.push(Span::styled(
                    format!("  {tokens}tok"),
                    Style::default().fg(theme.muted),
                ));
            }
            if let Some(pct) = summary.context_percent {
                spans.push(Span::styled(
                    format!("  ctx{pct}%"),
                    Style::default().fg(theme.muted),
                ));
            }
            let cost = match summary.cost_usd {
                Some(usd) if summary.cost_estimated => format!("~${usd:.4}"),
                Some(usd) => format!("${usd:.4}"),
                None => "–".to_string(),
            };
            spans.push(Span::styled(
                format!("  {cost}"),
                Style::default().fg(theme.muted),
            ));
        } else {
            spans.push(Span::styled(
                self.chat.as_str().to_string(),
                Style::default().fg(theme.fg),
            ));
        }
        Widget::render(Paragraph::new(Line::from(spans)), area, buf);
    }

    fn render_transcript(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let lines: Vec<Line> = self
            .tlines
            .iter()
            .map(|line| {
                let color = match line.kind {
                    LineKind::User => theme.white,
                    LineKind::Assistant => theme.fg,
                    LineKind::ToolFold | LineKind::ToolBody => theme.muted,
                    LineKind::Notice => theme.yellow,
                    LineKind::Divider => theme.blue,
                };
                let color = if line.text.starts_with("  +") && !line.text.starts_with("  +++") {
                    theme.green
                } else if line.text.starts_with("  -") && !line.text.starts_with("  ---") {
                    theme.red
                } else {
                    color
                };
                Line::from(Span::styled(line.text.clone(), Style::default().fg(color)))
            })
            .collect();
        Widget::render(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((self.transcript_top as u16, 0)),
            area,
            buf,
        );
    }

    fn render_attention(
        &self,
        item: &AttentionItem,
        area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
        pending_count: usize,
    ) {
        let mut lines = Vec::new();
        if pending_count > 1 {
            lines.push(Line::styled(
                format!("(1 of {pending_count} pending)"),
                Style::default().fg(theme.muted),
            ));
        }
        match &item.body {
            AttentionBody::Approval {
                tool,
                args,
                preview,
                reason,
            } => {
                lines.push(Line::styled(
                    format!(
                        "approval: {} {}",
                        gakode_core::sanitize(tool),
                        gakode_core::sanitize(&args.to_string())
                    ),
                    Style::default().fg(theme.fg),
                ));
                if let Some(reason) = reason {
                    lines.push(Line::styled(
                        format!("reason: {}", gakode_core::sanitize(reason)),
                        Style::default().fg(theme.muted),
                    ));
                }
                if let Some(ToolDisplay::Diff { path, unified }) = preview {
                    lines.push(Line::styled(
                        format!("diff: {}", gakode_core::sanitize(path)),
                        Style::default().fg(theme.muted),
                    ));
                    for diff_line in transcript::diff_lines(unified) {
                        let color = if diff_line.starts_with('+') && !diff_line.starts_with("+++") {
                            theme.green
                        } else if diff_line.starts_with('-') && !diff_line.starts_with("---") {
                            theme.red
                        } else {
                            theme.fg
                        };
                        lines.push(Line::from(Span::styled(
                            diff_line,
                            Style::default().fg(color),
                        )));
                    }
                }
                lines.push(Line::styled(
                    "[y] approve  [Y] approve+remember  [A] approve all  [n] deny",
                    Style::default().fg(theme.muted),
                ));
            }
            AttentionBody::Question {
                question,
                options,
                allow_freeform,
            } => {
                lines.push(Line::styled(
                    format!("question: {}", gakode_core::sanitize(question)),
                    Style::default().fg(theme.fg),
                ));
                match &self.attention_state.question {
                    QuestionState::Options { selected } => {
                        for (i, option) in options.iter().enumerate() {
                            let marker = if i == *selected { "> " } else { "  " };
                            let color = if i == *selected {
                                theme.light_blue
                            } else {
                                theme.fg
                            };
                            lines.push(Line::styled(
                                format!("{marker}{}", gakode_core::sanitize(&option.label)),
                                Style::default().fg(color),
                            ));
                        }
                        if *allow_freeform {
                            lines.push(Line::styled(
                                "[/] free text",
                                Style::default().fg(theme.muted),
                            ));
                        }
                    }
                    QuestionState::Freeform { text } => {
                        lines.push(Line::styled(
                            format!("> {text}"),
                            Style::default().fg(theme.fg),
                        ));
                    }
                }
            }
        }
        Widget::render(Paragraph::new(lines).wrap(Wrap { trim: false }), area, buf);
    }

    /// Title text by prompt state; a pending image is folded in here instead of taking its
    /// own text row.
    fn prompt_title(&self, question_free_text: bool) -> String {
        let base = if self.editing {
            match self.prompt.buffer.mode() {
                VimMode::Insert => " INSERT  ESC RET: send  C-RET: send ",
                VimMode::Normal => " NORMAL  RET: send  i: insert  ESC: transcript ",
                _ => " ESC: back to normal mode ",
            }
        } else if question_free_text {
            " answer the question above "
        } else {
            " i: write a message "
        };
        match &self.prompt.pending_image {
            Some(image) => {
                // Titles render raw, unfiltered-for-control-characters text (ratatui 0.29), so
                // the displayed path is sanitized and \n/\t are also flattened; the stored path
                // is untouched.
                let shown = gakode_core::sanitize(&image.path).replace(['\n', '\t'], " ");
                format!("{} [image: {}] ", base.trim_end(), shown)
            }
            None => base.to_string(),
        }
    }

    /// Draws the bordered prompt and its wrapped text, returning the cursor: scrolled to
    /// follow the cursor only while editing, otherwise always from the top, and only reported
    /// when there is editable text area to put it in.
    fn render_prompt(
        &self,
        area: Rect,
        buf: &mut Buffer,
        cx: &RenderCx,
        question_free_text: bool,
    ) -> Option<(u16, u16)> {
        let theme = cx.theme;
        let border_style = Style::default().fg(if self.editing { theme.blue } else { theme.gray });
        let block = Block::default()
            .borders(Borders::TOP)
            .border_style(border_style)
            .title(Span::styled(
                self.prompt_title(question_free_text),
                border_style,
            ));
        let inner = block.inner(area);
        Widget::render(block, area, buf);

        let (rows, (cursor_row, cursor_col)) = wrap_prompt_lines(
            self.prompt.buffer.lines(),
            inner.width,
            self.prompt.buffer.cursor(),
        );
        let scroll = if self.editing {
            (cursor_row + 1).saturating_sub(inner.height as usize)
        } else {
            0
        };
        let lines: Vec<Line> = rows
            .iter()
            .skip(scroll)
            .take(inner.height as usize)
            .map(|row| Line::styled(row.clone(), Style::default().fg(theme.fg)))
            .collect();
        Widget::render(Paragraph::new(lines), inner, buf);

        if self.editing && cx.focused && inner.width > 0 && inner.height > 0 {
            // `cursor_row - scroll` is always below `inner.height` by construction of `scroll`.
            Some((
                inner.x + cursor_col as u16,
                inner.y + (cursor_row - scroll) as u16,
            ))
        } else {
            None
        }
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new(ChatId::default())
    }
}

/// Row heights for the header, transcript, attention panel and the (bordered) prompt block,
/// shared by `render()` and `message()`'s area update. Saturating so a pane shorter than the
/// header and prompt never underflows or panics.
struct ChatLayout {
    header: u16,
    transcript: u16,
    attention: u16,
    prompt: u16,
}

fn chat_layout(rows: u16, attention_present: bool) -> ChatLayout {
    let header = rows.min(1);
    let remaining = rows.saturating_sub(header);
    let prompt = remaining.min(4);
    let remaining = remaining.saturating_sub(prompt);
    let attention = if attention_present {
        remaining.min(6)
    } else {
        0
    };
    let transcript = remaining.saturating_sub(attention);
    ChatLayout {
        header,
        transcript,
        attention,
        prompt,
    }
}

/// Heights `message()`'s area update reserves for the transcript and the prompt's inner text
/// rows (the vim page size), minus the (unknown at that point) attention panel; a pending
/// approval still gets its own space once the next `render()` actually draws it.
fn layout_heights_without_attention(rows: u16) -> (u16, u16) {
    let layout = chat_layout(rows, false);
    (layout.transcript, layout.prompt.saturating_sub(1))
}

/// Maps one logical prompt line to visual rows wrapped at `width` cells, and, when `cursor_col`
/// (a grapheme index into this line) is given, the `(row, column)` it lands at.
fn wrap_line(
    text: &str,
    width: u16,
    cursor_col: Option<usize>,
) -> (Vec<String>, Option<(usize, usize)>) {
    let width = width.max(1) as usize;
    let mut rows = vec![String::new()];
    let mut row_width = 0usize;
    let mut cursor_pos = None;
    let mut index = 0usize;
    let line = Line::styled(text.to_string(), Style::default());
    for grapheme in line.styled_graphemes(Style::default()) {
        let symbol = grapheme.symbol;
        let is_control = symbol.chars().next().is_some_and(char::is_control);
        let draw = if is_control { " " } else { symbol };
        let cell_width = Span::raw(draw).width();
        if cell_width > 0 && row_width > 0 && row_width + cell_width > width {
            rows.push(String::new());
            row_width = 0;
        }
        if cursor_col == Some(index) {
            // A zero-width grapheme (e.g. U+200B) never triggers the row push above, so a
            // cursor on one that ends an exactly full row would otherwise land at column
            // `width`, one past the last valid cell.
            cursor_pos = Some((rows.len() - 1, row_width.min(width - 1)));
        }
        if cell_width > 0 {
            let last = rows.len() - 1;
            rows[last].push_str(draw);
            row_width += cell_width;
        }
        index += 1;
    }
    if cursor_col == Some(index) {
        cursor_pos = Some(if row_width >= width {
            rows.push(String::new());
            (rows.len() - 1, 0)
        } else {
            (rows.len() - 1, row_width)
        });
    }
    (rows, cursor_pos)
}

/// Wraps every buffer line and locates `cursor` (a `TextBuffer::cursor()` position) across the
/// resulting visual rows. Row and column stay `usize`: a huge paste can produce more visual
/// rows than fit in a `u16`, and callers convert only the bounded on-screen offset.
fn wrap_prompt_lines(lines: &[String], width: u16, cursor: Pos) -> (Vec<String>, (usize, usize)) {
    let mut rows: Vec<String> = Vec::new();
    let mut cursor_pos = (0usize, 0usize);
    for (i, line) in lines.iter().enumerate() {
        let col = if i == cursor.line {
            Some(cursor.col)
        } else {
            None
        };
        let (line_rows, pos) = wrap_line(line, width, col);
        if let Some((row, column)) = pos {
            cursor_pos = (rows.len() + row, column);
        }
        rows.extend(line_rows);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    (rows, cursor_pos)
}

fn state_label(state: &ChatState) -> String {
    match state {
        ChatState::Idle => "idle".to_string(),
        ChatState::Starting => "starting".to_string(),
        ChatState::Thinking => "thinking".to_string(),
        ChatState::Responding => "responding".to_string(),
        ChatState::Tool => "running a tool".to_string(),
        ChatState::WaitingApproval => "waiting for approval".to_string(),
        ChatState::WaitingQuestion => "waiting for an answer".to_string(),
        ChatState::WaitingAgents => "waiting for sub-agents".to_string(),
        ChatState::RateLimited { until: Some(ts) } => format!("rate limited until {ts}"),
        ChatState::RateLimited { until: None } => "rate limited".to_string(),
        ChatState::Compacting => "compacting".to_string(),
        ChatState::Failed { message } => format!("failed: {}", gakode_core::sanitize(message)),
        ChatState::Interrupted => "interrupted".to_string(),
    }
}

fn state_color(state: &ChatState, theme: &Theme) -> Color {
    match state {
        ChatState::Failed { .. } | ChatState::RateLimited { .. } => theme.red,
        ChatState::WaitingApproval | ChatState::WaitingQuestion | ChatState::WaitingAgents => {
            theme.yellow
        }
        ChatState::Interrupted => theme.coral,
        _ => theme.fg,
    }
}

/// Builds the fenced block inserted into the prompt; pure and sanitized so it is testable
/// without a `Cx` even though the content now always arrives through the worker (D-13).
fn fenced_block(path: &str, content: &str) -> String {
    format!("\n```{path}\n{}\n```\n", gakode_core::sanitize(content))
}

fn delete_actions(chat: ChatId, project: Option<ProjectId>, and_new: bool) -> Vec<Action> {
    let mut yes = vec![
        Action::Request {
            req: ClientRequest::ChatDelete { chat },
            then: Then::Nothing,
        },
        Action::CloseWindow,
    ];
    if and_new && let Some(project) = project {
        yes.push(Action::Request {
            req: ClientRequest::ChatCreate {
                new: NewChat {
                    project,
                    agent: None,
                    profile: None,
                    title: None,
                },
            },
            then: Then::Open {
                place: Place::Current,
            },
        });
    }
    yes
}

fn needs_unjailed_confirmation(turning_on: bool, jailed: bool) -> bool {
    turning_on && !jailed
}

fn auto_edit_action(chat: ChatId, on: bool, jailed: bool) -> Action {
    let req = ClientRequest::ChatUpdate {
        chat,
        change: ChatChange::AutoEdit { on },
    };
    if needs_unjailed_confirmation(on, jailed) {
        Action::Confirm {
            text: "Automatic edits in an unjailed project can write anywhere you can. Continue?"
                .into(),
            yes: vec![Action::Request {
                req,
                then: Then::Nothing,
            }],
        }
    } else {
        Action::Request {
            req,
            then: Then::Nothing,
        }
    }
}

/// Built from a ChatUpdate response's `ServiceError::EngineChange` (IF-07): offers a new chat
/// using the profile that would have changed the engine, instead of applying it in place.
fn engine_change_actions(project: Option<ProjectId>, profile: String) -> Vec<Action> {
    let Some(project) = project else {
        return Vec::new();
    };
    vec![Action::Confirm {
        text: format!(
            "The \"{profile}\" profile uses a different engine; start a new chat with it?"
        ),
        yes: vec![Action::Request {
            req: ClientRequest::ChatCreate {
                new: NewChat {
                    project,
                    agent: None,
                    profile: Some(profile),
                    title: None,
                },
            },
            then: Then::Open {
                place: Place::Current,
            },
        }],
    }]
}

impl View for ChatView {
    fn spec(&self) -> ViewSpec {
        ViewSpec::chat(&self.chat)
    }

    fn title(&self) -> String {
        self.summary
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| self.chat.as_str().to_string())
    }

    fn capture(&self) -> Capture {
        if self.editing {
            if self.prompt.buffer.mode() == VimMode::Normal {
                Capture::Normal
            } else {
                Capture::Text
            }
        } else if matches!(
            self.attention_state.question,
            QuestionState::Freeform { .. }
        ) {
            Capture::Text
        } else {
            Capture::Normal
        }
    }

    fn open(&mut self, cx: &mut Cx) {
        self.watch_tag = Some(cx.request(ClientRequest::ChatWatch {
            chat: self.chat.clone(),
        }));
    }

    fn close(&mut self, cx: &mut Cx) {
        cx.request(ClientRequest::ChatUnwatch {
            chat: self.chat.clone(),
        });
    }

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        match ev {
            InputEvent::Key { key } => self.handle_key(*key, cx),
            InputEvent::Paste { text } => {
                if self.editing {
                    self.prompt.paste(text);
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, id: &str, cx: &mut Cx) -> Handled {
        match id {
            "chat.stop" => self.stop_turn(cx),
            "chat.toggle-window" => cx.act(Action::CloseWindow),
            "chat.rename" => self.rename(cx),
            "chat.compact" => cx.act(Action::Request {
                req: ClientRequest::ChatCompact {
                    chat: self.chat.clone(),
                },
                then: Then::Nothing,
            }),
            "chat.delete" => self.delete(cx, false),
            "chat.delete-and-new" => self.delete(cx, true),
            "chat.profile" => self.pick_profile(cx),
            "chat.agent" => self.pick_agent(cx),
            "chat.next-agent" => self.next_agent(cx),
            "chat.toggle-auto-edit" => self.toggle_auto_edit(cx),
            "chat.add-file" => self.add_file(cx),
            "chat.approve-all" => self.approve_all(cx),
            "chat.approve-and-remember" => self.decide_first(cx, Decision::AllowAndRemember),
            "chat.reject-next" => self.decide_first(cx, Decision::Deny { reason: None }),
            _ => return Handled::No,
        }
        Handled::Yes
    }

    fn message(&mut self, value: serde_json::Value, cx: &mut Cx) {
        if let Some(area) = value.get("area") {
            let cols = area.get("cols").and_then(|v| v.as_u64()).unwrap_or(80) as u16;
            let rows = area.get("rows").and_then(|v| v.as_u64()).unwrap_or(24) as u16;
            self.apply_area(cols, rows);
            return;
        }
        if let Some(text) = value.get("set_prompt_text").and_then(|v| v.as_str()) {
            self.prompt.buffer.set_text(text);
            return;
        }
        if let Some(path) = value.get("add_file").and_then(|v| v.as_str()) {
            self.request_add_file(cx, path.to_string());
            return;
        }
        if let Some(profile) = value.get("set_profile").and_then(|v| v.as_str()) {
            let profile = profile.to_string();
            let tag = cx.request(ClientRequest::ChatUpdate {
                chat: self.chat.clone(),
                change: ChatChange::Profile {
                    profile: profile.clone(),
                },
            });
            self.pending_profile = Some((tag, profile));
        }
    }

    fn push(&mut self, push: &Push, _cx: &mut Cx) {
        match push {
            Push::Chat { chat, item } if *chat == self.chat => match item {
                ChatPush::Reset { snapshot } => {
                    self.project = Some(snapshot.summary.project.clone());
                    self.summary = Some(snapshot.summary.clone());
                    self.live_text = snapshot.live_text.clone();
                    self.live_reasoning = snapshot.live_reasoning.clone();
                    self.more_before = snapshot.more_before;
                    self.running.clear();
                    self.snapshot = Some(snapshot.clone());
                    self.rebuild_transcript();
                }
                ChatPush::Record { record } => self.apply_record_push(record),
                ChatPush::Live { event } => self.apply_live_push(event),
            },
            Push::Overview { overview } => {
                if let Some(summary) = overview.chats.iter().find(|s| s.id == self.chat) {
                    self.project = Some(summary.project.clone());
                    self.summary = Some(summary.clone());
                }
            }
            Push::TermExited { term, .. } => {
                if let Some((pending_term, path)) = self.pending_edit_term.take() {
                    if &pending_term == term {
                        if let Ok(text) = std::fs::read_to_string(&path) {
                            self.prompt.buffer.set_text(&gakode_core::sanitize(&text));
                        }
                        let _ = std::fs::remove_file(&path);
                    } else {
                        self.pending_edit_term = Some((pending_term, path));
                    }
                }
            }
            _ => {}
        }
    }

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        if Some(tag) == self.pending_edit_tag {
            self.pending_edit_tag = None;
            if let ClientResult::Ok {
                value: ClientResponse::Term { id },
            } = result
            {
                if let Some(path) = self.pending_edit_path.take() {
                    self.pending_edit_term = Some((id.clone(), path));
                }
                cx.act(Action::Open {
                    spec: ViewSpec::term(id),
                    place: Place::Split,
                });
            }
            return;
        }
        if Some(tag) == self.watch_tag {
            self.watch_tag = None;
            return;
        }
        if let Some((profile_tag, profile)) = self.pending_profile.clone()
            && tag == profile_tag
        {
            self.pending_profile = None;
            match result {
                ClientResult::Err {
                    error: ServiceError::EngineChange,
                } => {
                    for action in engine_change_actions(self.project.clone(), profile) {
                        cx.act(action);
                    }
                }
                ClientResult::Err { error } => {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Error,
                        text: error.to_string(),
                    });
                }
                ClientResult::Ok { .. } => {}
            }
            return;
        }
        if let Some((add_tag, path)) = self.pending_add_file.clone()
            && tag == add_tag
        {
            self.pending_add_file = None;
            let ok = if let ClientResult::Ok {
                value: ClientResponse::Tool { result },
            } = result
                && result.status == ToolStatus::Ok
            {
                let text = result
                    .content
                    .iter()
                    .find_map(|c| match c {
                        ToolContent::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                self.prompt.buffer.insert(&fenced_block(&path, &text));
                true
            } else {
                false
            };
            if !ok {
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: format!("could not read {path}"),
                });
            }
            return;
        }
        if Some(tag) == self.history_tag {
            self.history_tag = None;
            if let ClientResult::Ok {
                value: ClientResponse::Records { records },
            } = result
            {
                self.apply_history(records.clone());
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let attention_item = self.current_attention_owned(cx);
        if let Some(item) = &attention_item {
            self.sync_attention_state(item);
        }
        let layout = chat_layout(area.height, attention_item.is_some());
        let header_area = Rect::new(area.x, area.y, area.width, layout.header);
        let transcript_area = Rect::new(
            area.x,
            area.y + layout.header,
            area.width,
            layout.transcript,
        );
        let attention_area = Rect::new(
            area.x,
            area.y + layout.header + layout.transcript,
            area.width,
            layout.attention,
        );
        let prompt_area = Rect::new(
            area.x,
            area.y + layout.header + layout.transcript + layout.attention,
            area.width,
            layout.prompt,
        );
        self.transcript_rows = layout.transcript;
        self.prompt_rows = layout.prompt.saturating_sub(1);
        self.sync_transcript_view();
        self.render_header(header_area, buf, cx.theme);
        self.render_transcript(transcript_area, buf, cx.theme);
        if let Some(item) = &attention_item {
            let pending_count = self.pending_count(cx);
            self.render_attention(item, attention_area, buf, cx.theme, pending_count);
        }
        let question_free_text = matches!(
            &attention_item,
            Some(item) if matches!(&item.body, AttentionBody::Question { allow_freeform: true, .. })
        );
        self.render_prompt(prompt_area, buf, cx, question_free_text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::testing::chat_summary;
    use gakode_contracts::{Message, Overview, Role, ToolCall, ToolResult};

    #[test]
    fn needs_unjailed_confirmation_only_when_turning_on_in_an_unjailed_project() {
        assert!(needs_unjailed_confirmation(true, false));
        assert!(!needs_unjailed_confirmation(true, true));
        assert!(!needs_unjailed_confirmation(false, false));
    }

    #[test]
    fn auto_edit_action_confirms_first_in_an_unjailed_project() {
        let chat = ChatId::new();
        let Action::Confirm { yes, .. } = auto_edit_action(chat, true, false) else {
            panic!("expected a confirm action")
        };
        assert_eq!(yes.len(), 1);
        let Action::Request { req, then } = &yes[0] else {
            panic!("expected a request action")
        };
        assert!(matches!(then, Then::Nothing));
        let ClientRequest::ChatUpdate { change, .. } = req else {
            panic!("expected a ChatUpdate request")
        };
        assert!(matches!(change, ChatChange::AutoEdit { on: true }));
    }

    #[test]
    fn auto_edit_action_runs_immediately_in_a_jailed_project() {
        let chat = ChatId::new();
        let Action::Request { req, then } = auto_edit_action(chat, true, true) else {
            panic!("expected a request action")
        };
        assert!(matches!(then, Then::Nothing));
        let ClientRequest::ChatUpdate { change, .. } = req else {
            panic!("expected a ChatUpdate request")
        };
        assert!(matches!(change, ChatChange::AutoEdit { on: true }));
    }

    #[test]
    fn delete_actions_with_and_new_also_creates_a_chat_in_the_same_project() {
        let chat = ChatId::new();
        let project = ProjectId::from_root(std::path::Path::new("/tmp/gakode-test-project"));
        let actions = delete_actions(chat, Some(project), true);
        assert!(actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatDelete { .. },
                ..
            }
        )));
        assert!(actions.iter().any(|a| matches!(a, Action::CloseWindow)));
        assert!(actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCreate { .. },
                then: Then::Open {
                    place: Place::Current
                }
            }
        )));
    }

    #[test]
    fn delete_actions_without_and_new_does_not_create_a_chat() {
        let chat = ChatId::new();
        let actions = delete_actions(chat, None, false);
        assert_eq!(actions.len(), 2);
        assert!(!actions.iter().any(|a| matches!(
            a,
            Action::Request {
                req: ClientRequest::ChatCreate { .. },
                ..
            }
        )));
    }

    #[test]
    fn engine_change_actions_offer_a_new_chat_with_the_new_profile() {
        let project = ProjectId::from_root(std::path::Path::new("/tmp/gakode-test-project"));
        let actions = engine_change_actions(Some(project), "private".to_string());
        assert_eq!(actions.len(), 1);
        let Action::Confirm { yes, .. } = &actions[0] else {
            panic!("expected a confirm action")
        };
        assert_eq!(yes.len(), 1);
        let Action::Request { req, then } = &yes[0] else {
            panic!("expected a request action")
        };
        assert!(matches!(
            then,
            Then::Open {
                place: Place::Current
            }
        ));
        let ClientRequest::ChatCreate { new } = req else {
            panic!("expected a ChatCreate request")
        };
        assert_eq!(new.profile.as_deref(), Some("private"));
    }

    #[test]
    fn engine_change_actions_without_a_project_offers_nothing() {
        assert!(engine_change_actions(None, "private".to_string()).is_empty());
    }

    #[test]
    fn fenced_block_wraps_sanitized_content_in_a_fence_named_by_path() {
        let block = fenced_block("a.rs", "hi\u{1b}there");
        assert!(block.contains("a.rs"));
        assert!(block.contains("hithere"));
        assert!(!block.contains('\u{1b}'));
    }

    #[test]
    fn state_label_describes_rate_limited_and_failed_states() {
        assert_eq!(
            state_label(&ChatState::RateLimited { until: Some(42) }),
            "rate limited until 42"
        );
        assert_eq!(
            state_label(&ChatState::Failed {
                message: "boom".into()
            }),
            "failed: boom"
        );
        assert_eq!(state_label(&ChatState::Interrupted), "interrupted");
        assert_eq!(state_label(&ChatState::Idle), "idle");
    }

    #[test]
    fn layout_heights_reserve_the_header_and_bordered_prompt_rows() {
        let (transcript, prompt) = layout_heights_without_attention(24);
        assert_eq!(prompt, 3);
        assert_eq!(transcript, 19);
    }

    #[test]
    fn wrap_line_wraps_at_the_exact_width() {
        let (rows, cursor) = wrap_line("abcdef", 3, Some(3));
        assert_eq!(rows, vec!["abc".to_string(), "def".to_string()]);
        assert_eq!(cursor, Some((1, 0)));
    }

    #[test]
    fn wrap_line_wraps_by_cell_width_not_grapheme_count() {
        let (rows, _) = wrap_line("ab你cd", 3, None);
        assert_eq!(
            rows,
            vec!["ab".to_string(), "你c".to_string(), "d".to_string()]
        );
    }

    #[test]
    fn wrap_line_draws_a_tab_as_one_space() {
        let (rows, cursor) = wrap_line("a\tb", 10, Some(1));
        assert_eq!(rows, vec!["a b".to_string()]);
        assert_eq!(cursor, Some((0, 1)));
    }

    #[test]
    fn wrap_line_cursor_past_an_exactly_full_row_starts_a_new_one() {
        let (rows, cursor) = wrap_line("abc", 3, Some(3));
        assert_eq!(rows, vec!["abc".to_string(), String::new()]);
        assert_eq!(cursor, Some((1, 0)));
    }

    #[test]
    fn wrap_line_cursor_on_a_zero_width_grapheme_after_an_exact_full_row_stays_within_width() {
        let (rows, cursor) = wrap_line("abc\u{200b}", 3, Some(3));
        assert_eq!(rows, vec!["abc".to_string()]);
        assert_eq!(cursor, Some((0, 2)));
    }

    #[test]
    fn wrap_prompt_lines_handles_more_than_three_buffer_lines() {
        let lines = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        let (rows, cursor) = wrap_prompt_lines(&lines, 10, Pos { line: 3, col: 0 });
        assert_eq!(rows, lines);
        assert_eq!(cursor, (3, 0));
    }

    fn record(seq: u64, body: LogBody) -> LogRecord {
        LogRecord {
            v: 1,
            seq,
            at: seq,
            body,
        }
    }

    fn text_message(role: Role, text: &str) -> Message {
        Message {
            role,
            parts: vec![Part::Text {
                text: text.to_string(),
            }],
        }
    }

    fn snapshot(chat: &ChatId, records: Vec<LogRecord>) -> ChatSnapshot {
        ChatSnapshot {
            summary: chat_summary(chat.as_str(), ChatState::Idle),
            records,
            more_before: None,
            live_text: String::new(),
            live_reasoning: String::new(),
        }
    }

    struct ReferenceReplay {
        view: ChatView,
        rebuilds: usize,
    }

    impl ReferenceReplay {
        fn new(snapshot: ChatSnapshot) -> Self {
            let mut view = ChatView::new(snapshot.summary.id.clone());
            view.snapshot = Some(snapshot);
            let mut reference = Self { view, rebuilds: 0 };
            reference.rebuild();
            reference
        }

        fn rebuild(&mut self) {
            let view = &mut self.view;
            let records: &[LogRecord] = view
                .snapshot
                .as_ref()
                .map(|s| s.records.as_slice())
                .unwrap_or(&[]);
            let built = transcript::build(
                records,
                &view.live_text,
                &view.live_reasoning,
                &view.expanded,
            );
            let was_at_bottom = view.transcript.cursor().line + 1 >= view.tlines.len().max(1);
            let mut tlines = built.lines;
            let mut text = built.text;
            for (call, info) in &view.running {
                let line = format!("⏵ {} {}", info.name, gakode_core::sanitize(&info.detail));
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&line);
                tlines.push(TLine {
                    text: line,
                    call: Some(call.clone()),
                    path: None,
                    agent_chat: None,
                    message_start: true,
                    kind: LineKind::ToolFold,
                });
            }
            view.tlines = tlines;
            let old_cursor = view.transcript.cursor();
            view.transcript.set_text(&text);
            let max_line = view.tlines.len().saturating_sub(1);
            let line = if was_at_bottom {
                max_line
            } else {
                old_cursor.line.min(max_line)
            };
            view.transcript.set_cursor(Pos { line, col: 0 });
            view.sync_transcript_view();
            self.rebuilds += 1;
        }

        fn apply_record(&mut self, record: LogRecord) {
            let view = &mut self.view;
            if let Some(snapshot) = &mut view.snapshot {
                snapshot.records.push(record.clone());
            }
            if let LogBody::Message { message, .. } = &record.body {
                for part in &message.parts {
                    if let Part::ToolOutput { call_id, .. } = part {
                        view.running.remove(call_id);
                    }
                }
            }
            if matches!(record.body, LogBody::Message { .. }) {
                view.live_text.clear();
                view.live_reasoning.clear();
            }
            self.rebuild();
        }

        fn apply_live(&mut self, event: &LiveEvent) {
            let view = &mut self.view;
            match event {
                LiveEvent::TextDelta { text } => view.live_text.push_str(text),
                LiveEvent::ReasoningDelta { text } => view.live_reasoning.push_str(text),
                LiveEvent::StepReset => {
                    view.live_text.clear();
                    view.live_reasoning.clear();
                }
                LiveEvent::ToolRunning { call, name, detail } => {
                    view.running.insert(
                        call.clone(),
                        RunningInfo {
                            name: name.clone(),
                            detail: detail.clone(),
                        },
                    );
                }
                LiveEvent::ToolProgress { call, text } => {
                    if let Some(info) = view.running.get_mut(call) {
                        info.detail = text.clone();
                    }
                }
                _ => {}
            }
            self.rebuild();
        }

        fn toggle_fold(&mut self, call: &CallId) {
            if !self.view.expanded.remove(call) {
                self.view.expanded.insert(call.clone());
            }
            self.rebuild();
        }

        fn assert_matches(&self, view: &ChatView) {
            assert_eq!(self.view.tlines, view.tlines);
            assert_eq!(self.view.transcript.text(), view.transcript.text());
            assert_eq!(self.view.transcript.cursor(), view.transcript.cursor());
            assert_eq!(self.view.transcript_top, view.transcript_top);
        }
    }

    #[test]
    fn replay_matches_full_reference_after_every_event() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let tool_call_id = CallId::new();
        let tool_call = ToolCall {
            id: tool_call_id.clone(),
            provider_id: "p-1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path":"src/main.rs"}),
        };

        let seed = vec![record(
            1,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::User, "seed"),
            },
        )];

        let mut view = ChatView::new(chat.clone());
        let initial_snapshot = snapshot(&chat, seed.clone());
        view.project = Some(initial_snapshot.summary.project.clone());
        view.summary = Some(initial_snapshot.summary.clone());
        view.more_before = initial_snapshot.more_before;
        view.running.clear();
        view.snapshot = Some(initial_snapshot);
        view.rebuild_transcript();
        let mut reference = ReferenceReplay::new(snapshot(&chat, seed));
        reference.assert_matches(&view);

        let metadata = [
            record(
                2,
                LogBody::TurnStarted {
                    turn: turn.clone(),
                    model: gakode_core::config::ModelRef {
                        provider: "anthropic".into(),
                        model: "claude".into(),
                    },
                    variant: None,
                    command: None,
                },
            ),
            record(
                3,
                LogBody::Changed {
                    change: ChatChange::Title {
                        title: "renamed".into(),
                    },
                },
            ),
        ];
        for item in metadata {
            view.apply_record_push(&item);
            reference.apply_record(item);
            reference.assert_matches(&view);
        }

        view.apply_record_push(&record(
            4,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::User, "**hi** café"),
            },
        ));
        reference.apply_record(record(
            4,
            LogBody::Message {
                turn: turn.clone(),
                message: text_message(Role::User, "**hi** café"),
            },
        ));
        reference.assert_matches(&view);

        view.apply_live_push(&LiveEvent::ReasoningDelta {
            text: "thinking".into(),
        });
        reference.apply_live(&LiveEvent::ReasoningDelta {
            text: "thinking".into(),
        });
        reference.assert_matches(&view);

        view.transcript.set_cursor(Pos { line: 0, col: 0 });
        view.sync_transcript_view();
        reference
            .view
            .transcript
            .set_cursor(Pos { line: 0, col: 0 });
        reference.view.sync_transcript_view();
        view.apply_live_push(&LiveEvent::TextDelta {
            text: "first Δ".into(),
        });
        reference.apply_live(&LiveEvent::TextDelta {
            text: "first Δ".into(),
        });
        assert!(view.transcript.text().contains("first Δ"));
        reference.assert_matches(&view);

        let markdown_deltas = [" **bo", "ld**", " and `co", "de`"];
        for delta in markdown_deltas {
            view.apply_live_push(&LiveEvent::TextDelta { text: delta.into() });
            reference.apply_live(&LiveEvent::TextDelta { text: delta.into() });
            let reference_text = reference.view.transcript.text().to_string();
            let view_text = view.transcript.text().to_string();
            let reference_suffix = reference_text
                .rsplit_once('\n')
                .map_or(reference_text.as_str(), |(_, suffix)| suffix);
            let view_suffix = view_text
                .rsplit_once('\n')
                .map_or(view_text.as_str(), |(_, suffix)| suffix);
            assert_eq!(view_suffix, reference_suffix);
            reference.assert_matches(&view);
        }

        for _ in 0..100 {
            view.apply_live_push(&LiveEvent::TextDelta {
                text: "x".repeat(16),
            });
            reference.apply_live(&LiveEvent::TextDelta {
                text: "x".repeat(16),
            });
            reference.assert_matches(&view);
        }

        view.apply_live_push(&LiveEvent::ToolRunning {
            call: tool_call_id.clone(),
            name: "read_file".into(),
            detail: "0/2".into(),
        });
        reference.apply_live(&LiveEvent::ToolRunning {
            call: tool_call_id.clone(),
            name: "read_file".into(),
            detail: "0/2".into(),
        });
        reference.assert_matches(&view);

        view.apply_live_push(&LiveEvent::ToolProgress {
            call: tool_call_id.clone(),
            text: "1/2".into(),
        });
        reference.apply_live(&LiveEvent::ToolProgress {
            call: tool_call_id.clone(),
            text: "1/2".into(),
        });
        reference.assert_matches(&view);

        view.apply_live_push(&LiveEvent::StepReset);
        reference.apply_live(&LiveEvent::StepReset);
        reference.assert_matches(&view);

        let tool_output = record(
            5,
            LogBody::Message {
                turn: turn.clone(),
                message: Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::ToolCall {
                            call: tool_call.clone(),
                        },
                        Part::ToolOutput {
                            call_id: tool_call.id.clone(),
                            provider_id: "p-1".into(),
                            result: ToolResult {
                                status: ToolStatus::Ok,
                                content: vec![ToolContent::Text {
                                    text: "line1\nline2".into(),
                                }],
                                display: None,
                            },
                        },
                    ],
                },
            },
        );
        view.apply_record_push(&tool_output);
        reference.apply_record(tool_output);
        reference.assert_matches(&view);

        let fold_line = view
            .tlines
            .iter()
            .position(|line| line.call.as_ref() == Some(&tool_call_id))
            .expect("expected a tool fold line");
        view.transcript.set_cursor(Pos {
            line: fold_line,
            col: 0,
        });
        view.toggle_fold();
        reference.view.transcript.set_cursor(Pos {
            line: fold_line,
            col: 0,
        });
        reference.toggle_fold(&tool_call_id);
        reference.assert_matches(&view);

        let cancelled = record(
            6,
            LogBody::TurnFinished {
                turn: turn.clone(),
                outcome: gakode_contracts::FinishKind::Cancelled,
                error: None,
            },
        );
        view.apply_record_push(&cancelled);
        reference.apply_record(cancelled);
        reference.assert_matches(&view);

        let failed = record(
            7,
            LogBody::TurnFinished {
                turn,
                outcome: gakode_contracts::FinishKind::Failed,
                error: Some("boom".into()),
            },
        );
        view.apply_record_push(&failed);
        reference.apply_record(failed);
        reference.assert_matches(&view);

        let reset_records = vec![record(
            8,
            LogBody::Notice {
                text: "after reset".into(),
            },
        )];
        let reset_snapshot = snapshot(&chat, reset_records.clone());
        view.project = Some(reset_snapshot.summary.project.clone());
        view.summary = Some(reset_snapshot.summary.clone());
        view.live_text = reset_snapshot.live_text.clone();
        view.live_reasoning = reset_snapshot.live_reasoning.clone();
        view.more_before = reset_snapshot.more_before;
        view.running.clear();
        view.snapshot = Some(reset_snapshot);
        view.rebuild_transcript();
        reference = ReferenceReplay::new(snapshot(&chat, reset_records));
        reference.assert_matches(&view);
    }

    fn streaming_turn(turn: &gakode_core::TurnId, seq: u64) -> [LogRecord; 3] {
        [
            record(
                seq,
                LogBody::TurnStarted {
                    turn: turn.clone(),
                    model: gakode_core::config::ModelRef {
                        provider: "anthropic".into(),
                        model: "claude".into(),
                    },
                    variant: None,
                    command: None,
                },
            ),
            record(
                seq + 1,
                LogBody::Changed {
                    change: ChatChange::Title { title: "t".into() },
                },
            ),
            record(
                seq + 2,
                LogBody::Message {
                    turn: turn.clone(),
                    message: text_message(Role::User, "user"),
                },
            ),
        ]
    }

    #[test]
    fn only_committed_messages_rebuild_after_seed_sequence() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let mut view = ChatView::new(chat.clone());
        let seed = snapshot(
            &chat,
            vec![record(
                1,
                LogBody::Message {
                    turn: turn.clone(),
                    message: text_message(Role::User, "seed"),
                },
            )],
        );
        let mut reference = ReferenceReplay::new(seed.clone());
        view.snapshot = Some(seed);
        view.rebuild_transcript();
        let baseline = view.committed_rebuilds;
        for item in streaming_turn(&turn, 2) {
            view.apply_record_push(&item);
            reference.apply_record(item);
            reference.assert_matches(&view);
        }
        assert_eq!(view.committed_rebuilds - baseline, 1);
        let first = LiveEvent::TextDelta { text: "a".into() };
        view.apply_live_push(&first);
        reference.apply_live(&first);
        reference.assert_matches(&view);
        assert!(view.transcript.text().ends_with("\na"));
        let before_burst = reference.rebuilds;
        let delta = LiveEvent::TextDelta { text: "b".into() };
        for _ in 0..100 {
            view.apply_live_push(&delta);
            reference.apply_live(&delta);
            reference.assert_matches(&view);
        }
        assert_eq!(reference.rebuilds - before_burst, 100);
        assert_eq!(view.committed_rebuilds - baseline, 1);
        let reply = format!("a{}", "b".repeat(100));
        let committed = record(
            5,
            LogBody::Message {
                turn,
                message: text_message(Role::Assistant, &reply),
            },
        );
        view.apply_record_push(&committed);
        reference.apply_record(committed);
        reference.assert_matches(&view);
        assert_eq!(view.transcript.text().matches(&reply).count(), 1);
        assert_eq!(view.snapshot.as_ref().unwrap().records.len(), 5);
        assert_eq!(view.committed_rebuilds - baseline, 2);
    }

    #[test]
    fn live_delta_keeps_cursor_when_reader_is_not_at_bottom() {
        let chat = ChatId::new();
        let turn = gakode_core::TurnId::new();
        let mut view = ChatView::new(chat.clone());
        view.snapshot = Some(snapshot(
            &chat,
            vec![
                record(
                    1,
                    LogBody::Message {
                        turn: turn.clone(),
                        message: text_message(Role::User, "a"),
                    },
                ),
                record(
                    2,
                    LogBody::Message {
                        turn,
                        message: text_message(Role::Assistant, "b"),
                    },
                ),
            ],
        ));
        view.rebuild_transcript();
        view.transcript.set_cursor(Pos { line: 0, col: 0 });
        view.sync_transcript_view();

        view.apply_live_push(&LiveEvent::TextDelta {
            text: "first".into(),
        });

        assert_eq!(view.transcript.cursor().line, 0);
        assert!(view.transcript.text().contains("first"));
    }

    fn render_cx<'a>(theme: &'a Theme, overview: &'a Overview, focused: bool) -> RenderCx<'a> {
        RenderCx {
            theme,
            focused,
            overview,
            now: 0,
        }
    }

    #[test]
    fn render_returns_no_cursor_when_not_editing() {
        let mut view = ChatView::new(ChatId::default());
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        assert_eq!(view.render(area, &mut buf, &cx), None);
    }

    #[test]
    fn render_returns_no_cursor_when_not_focused() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, false);
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        assert_eq!(view.render(area, &mut buf, &cx), None);
    }

    #[test]
    fn render_returns_the_cursor_when_editing_and_focused() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        view.prompt.buffer.insert("hi");
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        assert!(view.render(area, &mut buf, &cx).is_some());
    }

    #[test]
    fn layouts_render_without_a_panic_from_one_to_fourteen_rows() {
        let theme = Theme::default();
        let chat = ChatId::default();
        let item = AttentionItem {
            id: AttentionId::new(),
            project: ProjectId::from("p-test"),
            chat: chat.clone(),
            root_chat: chat.clone(),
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
        let overview = Overview::default();
        let overview_with_attention = Overview {
            attention: vec![item],
            ..Default::default()
        };
        let cx = render_cx(&theme, &overview, true);
        let cx_with_attention = render_cx(&theme, &overview_with_attention, true);
        for rows in 1..=14u16 {
            for attention_present in [false, true] {
                let layout = chat_layout(rows, attention_present);
                assert_eq!(
                    layout.header + layout.transcript + layout.attention + layout.prompt,
                    rows
                );
            }

            let mut view = ChatView::new(chat.clone());
            view.editing = true;
            let area = Rect::new(0, 0, 40, rows);
            let mut buf = Buffer::empty(area);
            view.render(area, &mut buf, &cx);

            let mut view = ChatView::new(chat.clone());
            view.editing = true;
            let mut buf = Buffer::empty(area);
            view.render(area, &mut buf, &cx_with_attention);
        }
    }

    fn row_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (0..area.width)
            .map(|x| {
                buf.cell((area.x + x, y))
                    .map(|cell| cell.symbol())
                    .unwrap_or(" ")
            })
            .collect()
    }

    #[test]
    fn wide_and_tall_prompt_text_scrolls_to_the_cursor_while_editing_and_resets_after() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        // Enter insert mode so the cursor can land exactly at the end of the line (col ==
        // length), matching where it sits right after typing.
        view.prompt.buffer.handle(
            Key {
                code: KeyCode::Char('i'),
                mods: Mods::default(),
            },
            3,
        );
        view.prompt.buffer.insert(&"x".repeat(90));
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 20, 24);

        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &cx);
        assert_eq!(cursor, Some((10, 23)));
        assert_eq!(row_text(&buf, area, 23).trim_end(), "x".repeat(10));

        view.editing = false;
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &cx);
        assert_eq!(cursor, None);
        assert_eq!(row_text(&buf, area, 21).trim_end(), "x".repeat(20));
    }

    #[test]
    fn pending_image_appears_in_the_title_without_taking_a_text_row() {
        let mut view = ChatView::new(ChatId::default());
        view.prompt.buffer.set_text("hello");
        view.prompt.pending_image = Some(attachment::PendingImage {
            path: "/tmp/shot.png".into(),
            media_type: "image/png",
        });
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 60, 24);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        assert!(row_text(&buf, area, 20).contains("[image: /tmp/shot.png]"));
        assert!(row_text(&buf, area, 21).trim_start().starts_with("hello"));
    }

    #[test]
    fn pending_image_path_control_characters_do_not_reach_the_rendered_title() {
        let mut view = ChatView::new(ChatId::default());
        let path = "/tmp/\u{1b}evil\nname.png".to_string();
        view.prompt.pending_image = Some(attachment::PendingImage {
            path: path.clone(),
            media_type: "image/png",
        });
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 60, 24);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        for y in 0..area.height {
            assert!(!row_text(&buf, area, y).chars().any(char::is_control));
        }
        assert_eq!(view.prompt.pending_image.as_ref().unwrap().path, path);
    }

    #[test]
    fn prompt_with_more_than_65535_rows_renders_with_the_cursor_inside_the_prompt_area() {
        let mut view = ChatView::new(ChatId::default());
        view.editing = true;
        view.prompt.buffer.set_text(&"\n".repeat(65535));
        view.prompt.buffer.set_cursor(Pos {
            line: 65535,
            col: 0,
        });
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview, true);
        let area = Rect::new(0, 0, 20, 24);
        let mut buf = Buffer::empty(area);
        let cursor = view.render(area, &mut buf, &cx);

        let Some((_, y)) = cursor else {
            panic!("expected a cursor while editing and focused")
        };
        assert!(y < area.height);
    }
}
