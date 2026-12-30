use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget, Wrap};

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
        let records: &[LogRecord] = self
            .snapshot
            .as_ref()
            .map(|s| s.records.as_slice())
            .unwrap_or(&[]);
        let built = transcript::build(
            records,
            &self.live_text,
            &self.live_reasoning,
            &self.expanded,
        );
        let was_at_bottom = self.transcript.cursor().line + 1 >= self.tlines.len().max(1);
        let mut tlines = built.lines;
        let mut text = built.text;
        for (call, info) in &self.running {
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
        self.tlines = tlines;
        let old_cursor = self.transcript.cursor();
        self.transcript.set_text(&text);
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

    fn render_prompt(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let mut lines: Vec<Line> = self
            .prompt
            .buffer
            .lines()
            .iter()
            .map(|l| Line::styled(l.clone(), Style::default().fg(theme.fg)))
            .collect();
        if let Some(image) = &self.prompt.pending_image {
            lines.push(Line::styled(
                format!("[image: {}]", image.path),
                Style::default().fg(theme.coral),
            ));
        }
        if lines.is_empty() {
            lines.push(Line::from(""));
        }
        Widget::render(Paragraph::new(lines), area, buf);
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new(ChatId::default())
    }
}

/// Heights `message()`'s area update reserves for the transcript and the prompt, using the same
/// constraints `render()` splits the real area with, minus the (unknown at that point) attention
/// panel; a pending approval still gets its own space once the next `render()` actually draws it.
fn layout_heights_without_attention(rows: u16) -> (u16, u16) {
    let area = Rect::new(0, 0, 1, rows);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(0),
            Constraint::Length(3),
        ])
        .split(area);
    (chunks[1].height, chunks[3].height)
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
                ChatPush::Record { record } => {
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
                    self.rebuild_transcript();
                }
                ChatPush::Live { event } => {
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
                    self.rebuild_transcript();
                }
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
        let attention_height = if attention_item.is_some() { 6 } else { 0 };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(attention_height),
                Constraint::Length(3),
            ])
            .split(area);
        self.transcript_rows = chunks[1].height;
        self.prompt_rows = chunks[3].height;
        self.sync_transcript_view();
        self.render_header(chunks[0], buf, cx.theme);
        self.render_transcript(chunks[1], buf, cx.theme);
        if let Some(item) = &attention_item {
            let pending_count = self.pending_count(cx);
            self.render_attention(item, chunks[2], buf, cx.theme, pending_count);
        }
        self.render_prompt(chunks[3], buf, cx.theme);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn layout_heights_reserve_the_header_and_prompt_rows() {
        let (transcript, prompt) = layout_heights_without_attention(24);
        assert_eq!(prompt, 3);
        assert_eq!(transcript, 24 - 1 - 3);
    }
}
