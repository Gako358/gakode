use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use gakode_contracts::{
    AttentionBody, AttentionItem, ChatState, ClientRequest, Decision, NoticeLevel, Overview, Push,
    QuestionOption,
};
use gakode_core::{AttentionId, ChatId, InputEvent, KeyCode, ProjectId};
use gakode_tui::{Action, Capture, Cx, Handled, PickItem, Place, RenderCx, Then, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::commands::{live_terminals, running_chats};
use crate::rows::{
    OverviewRow, StateKind, build_rows, chat_state_detail, chat_state_kind, chat_state_label,
    format_cost, format_tokens, mcp_failure_badge, project_state_detail, project_state_label,
    single_line,
};

/// A row's stable identity, used instead of a numeric index so selection survives
/// reordering.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RowKey {
    Project(ProjectId),
    Chat(ChatId),
}

/// `None`: never navigated, defaults to the top row; the first render pins it to that
/// row's stable id. `At`: a tracked row by stable id. `Disarmed`: the tracked row
/// vanished; targets nothing until the next navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    None,
    At(RowKey),
    Disarmed,
}

fn row_key(row: &OverviewRow) -> RowKey {
    match row {
        OverviewRow::Project(p) => RowKey::Project(p.id.clone()),
        OverviewRow::Chat { chat, .. } => RowKey::Chat(chat.id.clone()),
    }
}

fn row_target(row: &OverviewRow) -> ViewSpec {
    match row {
        OverviewRow::Project(p) => ViewSpec::project(&p.id),
        OverviewRow::Chat { chat, .. } => ViewSpec::chat(&chat.id),
    }
}

pub struct OverviewView {
    selected: Selection,
    offset: usize,
    filter: Option<ProjectId>,
    /// Per-chat approval/question captured at the last render; `None` before any render
    /// has happened, in which case `a`/`d`/`A` fall back to a fresh lookup (this is the
    /// only case tests/pickers.rs relies on; the real event loop always renders first).
    displayed: Option<HashMap<ChatId, RowAttention>>,
    /// Rows marked for deletion by `d`, executed by `x`.
    marked: HashSet<RowKey>,
}

struct RowAttention {
    approval: Option<AttentionId>,
    question: Option<(AttentionId, Vec<QuestionOption>, bool)>,
}

pub fn create(_arg: &Value) -> Box<dyn View> {
    Box::new(OverviewView::dashboard())
}

fn state_color(theme: &gakode_tui::Theme, kind: StateKind) -> ratatui::style::Color {
    match kind {
        StateKind::Waiting => theme.yellow,
        StateKind::Failed => theme.red,
        StateKind::Running => theme.cyan,
        StateKind::Idle => theme.muted,
    }
}

fn capture_row_attention(
    rows: &[OverviewRow],
    overview: &Overview,
) -> HashMap<ChatId, RowAttention> {
    rows.iter()
        .filter_map(|row| match row {
            OverviewRow::Chat { chat, .. } => Some((
                chat.id.clone(),
                RowAttention {
                    approval: find_approval(&chat.id, overview),
                    question: find_question(&chat.id, overview),
                },
            )),
            OverviewRow::Project(_) => None,
        })
        .collect()
}

fn find_approval(chat_id: &ChatId, overview: &Overview) -> Option<AttentionId> {
    overview
        .attention
        .iter()
        .find(|a| &a.chat == chat_id && matches!(a.body, AttentionBody::Approval { .. }))
        .map(|a| a.id.clone())
}

fn find_question(
    chat_id: &ChatId,
    overview: &Overview,
) -> Option<(AttentionId, Vec<QuestionOption>, bool)> {
    let item = overview
        .attention
        .iter()
        .find(|a| &a.chat == chat_id && matches!(a.body, AttentionBody::Question { .. }))?;
    let AttentionItem {
        body:
            AttentionBody::Question {
                options,
                allow_freeform,
                ..
            },
        ..
    } = item
    else {
        return None;
    };
    Some((item.id.clone(), options.clone(), *allow_freeform))
}

/// Every chat id directly under `rows[start]` (itself included), found by walking forward
/// while depth stays greater than the starting row's, matching `build_rows`'s DFS order.
fn subtree_chat_ids(rows: &[OverviewRow], start: usize) -> Vec<&ChatId> {
    let OverviewRow::Chat { chat, depth } = &rows[start] else {
        return Vec::new();
    };
    let mut ids = vec![&chat.id];
    for row in &rows[start + 1..] {
        match row {
            OverviewRow::Chat { chat: c, depth: d } if *d > *depth => ids.push(&c.id),
            _ => break,
        }
    }
    ids
}

/// Every row that deleting `marked` removes: a project takes its chats with it, and a chat
/// takes its sub-agents.
fn doomed_rows(rows: &[OverviewRow], marked: &HashSet<RowKey>) -> HashSet<RowKey> {
    let mut doomed = HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        let key = row_key(row);
        match row {
            OverviewRow::Project(_) => {
                if marked.contains(&key) {
                    doomed.insert(key);
                }
            }
            OverviewRow::Chat { chat, .. } => {
                if marked.contains(&key) || marked.contains(&RowKey::Project(chat.project.clone()))
                {
                    doomed.extend(
                        subtree_chat_ids(rows, i)
                            .into_iter()
                            .map(|id| RowKey::Chat(id.clone())),
                    );
                }
            }
        }
    }
    doomed
}

fn delete_requests(
    rows: &[OverviewRow],
    overview: &Overview,
    doomed: &HashSet<RowKey>,
) -> Vec<ClientRequest> {
    let mut requests: Vec<ClientRequest> = overview
        .terminals
        .iter()
        .filter(|t| {
            t.project
                .as_ref()
                .is_some_and(|p| doomed.contains(&RowKey::Project(p.clone())))
        })
        .map(|t| ClientRequest::TermClose { term: t.id.clone() })
        .collect();
    // The daemon deletes a root chat together with its sub-agents, but deletes only the
    // chat itself when it is a sub-agent or an orphan.
    let mut root_deleted = false;
    let mut projects = Vec::new();
    for row in rows {
        let is_doomed = doomed.contains(&row_key(row));
        match row {
            OverviewRow::Project(p) => {
                if is_doomed {
                    projects.push(ClientRequest::ProjectForget {
                        project: p.id.clone(),
                    });
                }
            }
            OverviewRow::Chat { chat, depth } => {
                if *depth == 0 {
                    root_deleted = false;
                }
                if is_doomed && !root_deleted {
                    requests.push(ClientRequest::ChatDelete {
                        chat: chat.id.clone(),
                    });
                    root_deleted = chat.parent.is_none();
                }
            }
        }
    }
    requests.extend(projects);
    requests
}

fn counted(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// Approval/question counts (deduplicated by `AttentionId`) are what "N waiting" counts;
/// `other` is chats stuck in `WaitingAgents` (no attention item of their own) and is
/// reported through `agents_waiting_badge` instead, never added to the total.
#[derive(Default)]
struct WaitingBreakdown {
    approvals: usize,
    questions: usize,
    other: usize,
}

impl WaitingBreakdown {
    fn total(&self) -> usize {
        self.approvals + self.questions
    }
}

fn waiting_breakdown(overview: &Overview, in_scope: impl Fn(&ChatId) -> bool) -> WaitingBreakdown {
    let mut approvals: HashSet<&AttentionId> = HashSet::new();
    let mut questions: HashSet<&AttentionId> = HashSet::new();
    for item in &overview.attention {
        if !in_scope(&item.chat) {
            continue;
        }
        match &item.body {
            AttentionBody::Approval { .. } => {
                approvals.insert(&item.id);
            }
            AttentionBody::Question { .. } => {
                questions.insert(&item.id);
            }
        }
    }
    let other = overview
        .chats
        .iter()
        .filter(|c| in_scope(&c.id) && matches!(c.state, ChatState::WaitingAgents))
        .count();
    WaitingBreakdown {
        approvals: approvals.len(),
        questions: questions.len(),
        other,
    }
}

fn project_chat_ids<'a>(overview: &'a Overview, project: &ProjectId) -> HashSet<&'a ChatId> {
    overview
        .chats
        .iter()
        .filter(|c| &c.project == project)
        .map(|c| &c.id)
        .collect()
}

/// `" (N waiting)"` when the row is too narrow for the detail; otherwise
/// `" (N waiting: X approval, Y question)"`, omitting a zero term.
fn waiting_badge(breakdown: &WaitingBreakdown, wide: bool) -> Option<String> {
    let total = breakdown.total();
    if total == 0 {
        return None;
    }
    if !wide {
        return Some(format!(" ({total} waiting)"));
    }
    let mut parts = Vec::new();
    if breakdown.approvals > 0 {
        parts.push(format!("{} approval", breakdown.approvals));
    }
    if breakdown.questions > 0 {
        parts.push(format!("{} question", breakdown.questions));
    }
    Some(format!(" ({total} waiting: {})", parts.join(", ")))
}

fn agents_waiting_badge(breakdown: &WaitingBreakdown) -> Option<String> {
    if breakdown.other == 0 {
        None
    } else {
        Some(format!(" ({} waiting on agents)", breakdown.other))
    }
}

/// Running/failed chats for one project; waiting chats are excluded here since they are
/// reported by `waiting_badge` instead.
fn project_chat_counts(overview: &Overview, project: &ProjectId) -> (usize, usize) {
    let mut running = 0;
    let mut failed = 0;
    for c in &overview.chats {
        if &c.project != project {
            continue;
        }
        match chat_state_kind(&c.state) {
            StateKind::Running => running += 1,
            StateKind::Failed => failed += 1,
            StateKind::Waiting | StateKind::Idle => {}
        }
    }
    (running, failed)
}

fn duplicate_project_names(overview: &Overview) -> HashSet<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for p in &overview.projects {
        *counts.entry(single_line(&p.name).into_owned()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .filter(|(_, c)| *c > 1)
        .map(|(name, _)| name)
        .collect()
}

/// A chat's project identity: the project's name, or the raw id when no matching
/// `ProjectSummary` is known; the short id is appended only when another project shares
/// the same (flattened) name. `dup_names` must come from every known project, not a
/// filtered subset, or the suffix would appear or disappear depending on the filter.
fn project_label(overview: &Overview, project: &ProjectId, dup_names: &HashSet<String>) -> String {
    match overview.projects.iter().find(|p| &p.id == project) {
        Some(p) => {
            let name = single_line(&p.name).into_owned();
            if dup_names.contains(&name) {
                format!("{name} ({})", single_line(short_project_id(project)))
            } else {
                name
            }
        }
        None => single_line(project.as_str()).into_owned(),
    }
}

/// Truncates to the first 8 *characters* (not bytes), so a multi-byte id can never be
/// sliced mid-character.
fn short_project_id(id: &ProjectId) -> &str {
    let s = id.as_str();
    match s.char_indices().nth(8) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

impl View for OverviewView {
    fn spec(&self) -> ViewSpec {
        ViewSpec::overview()
    }

    fn title(&self) -> String {
        "Overview".into()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, _cx: &mut Cx) {}

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        if key.mods.ctrl || key.mods.alt || key.mods.logo {
            return Handled::No;
        }
        match &key.code {
            KeyCode::Char('j') => {
                let overview = self.filtered_overview(cx.overview());
                let rows = build_rows(&overview);
                if !rows.is_empty() {
                    let idx = self.revalidate(&rows);
                    let next = match idx {
                        Some(i) => (i + 1).min(rows.len() - 1),
                        None => 0,
                    };
                    self.select_index(&rows, next);
                }
                Handled::Yes
            }
            KeyCode::Char('k') => {
                let overview = self.filtered_overview(cx.overview());
                let rows = build_rows(&overview);
                if !rows.is_empty() {
                    let idx = self.revalidate(&rows);
                    let next = match idx {
                        Some(i) => i.saturating_sub(1),
                        None => 0,
                    };
                    self.select_index(&rows, next);
                }
                Handled::Yes
            }
            KeyCode::Enter => {
                let overview = self.filtered_overview(cx.overview());
                let rows = build_rows(&overview);
                if let Some(i) = self.revalidate(&rows) {
                    cx.act(Action::Open {
                        spec: row_target(&rows[i]),
                        place: Place::Current,
                    });
                }
                Handled::Yes
            }
            KeyCode::Char('a') => {
                if let Some(id) = self.approval_for_selection(cx) {
                    send_decide_or_notice(cx, id, Decision::Allow);
                }
                Handled::Yes
            }
            KeyCode::Char('d') => {
                if let Some(id) = self.approval_for_selection(cx) {
                    send_decide_or_notice(cx, id, Decision::Deny { reason: None });
                } else {
                    self.toggle_mark(cx);
                }
                Handled::Yes
            }
            KeyCode::Char('x') => {
                self.delete_marked(cx);
                Handled::Yes
            }
            KeyCode::Char('A') => {
                if let Some((id, options, allow_freeform)) = self.question_for_selection(cx) {
                    answer_or_notice(cx, id, options, allow_freeform);
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }

    fn message(&mut self, _value: Value, _cx: &mut Cx) {}

    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}

    fn response(&mut self, _tag: u64, _result: &gakode_contracts::ClientResult, _cx: &mut Cx) {}

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let overview = self.filtered_overview(cx.overview);
        let theme = cx.theme;
        let rows = build_rows(&overview);
        if rows.is_empty() {
            self.selected = Selection::None;
            self.offset = 0;
            self.displayed = Some(HashMap::new());
            self.marked.clear();
            let message = if self.filter.is_some() {
                "this project is no longer available: p shows all"
            } else {
                "no projects yet: SPC p r adds one, SPC p d finds them"
            };
            Paragraph::new(Line::styled(message, Style::default().fg(theme.muted)))
                .render(area, buf);
            return None;
        }
        let selected_idx = self.revalidate(&rows);
        if matches!(self.selected, Selection::None)
            && let Some(i) = selected_idx
        {
            self.select_index(&rows, i);
        }
        self.displayed = Some(capture_row_attention(&rows, &overview));
        self.marked
            .retain(|key| rows.iter().any(|row| &row_key(row) == key));
        let doomed = doomed_rows(&rows, &self.marked);

        let visible = area.height.max(1) as usize;
        self.clamp_offset(selected_idx, rows.len(), visible);
        let dup_names = duplicate_project_names(cx.overview);
        let wide = area.width >= 60;
        let end = (self.offset + visible).min(rows.len());
        let lines: Vec<Line> = rows[self.offset..end]
            .iter()
            .enumerate()
            .map(|(rel_i, row)| {
                let i = self.offset + rel_i;
                let selected = Some(i) == selected_idx;
                let marker_style = if selected {
                    Style::default()
                        .fg(theme.white)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                let mut spans = vec![Span::styled(
                    if selected { "> " } else { "  " },
                    marker_style,
                )];
                if doomed.contains(&row_key(row)) {
                    spans.push(Span::styled(
                        "D ",
                        Style::default().fg(theme.red).add_modifier(Modifier::BOLD),
                    ));
                }
                match row {
                    OverviewRow::Project(p) => {
                        let mut state_text = project_state_label(&p.state).to_string();
                        if let gakode_contracts::ProjectState::Starting { since, .. } = &p.state {
                            let elapsed = cx.now.saturating_sub(*since) / 1000;
                            state_text = format!("{state_text} ({elapsed}s)");
                        }
                        spans.push(Span::styled(
                            single_line(&p.name).into_owned(),
                            Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::raw(format!(" [{state_text}] ")));
                        spans.push(Span::styled(
                            if p.jailed { "jailed" } else { "unjailed" },
                            Style::default().fg(theme.muted),
                        ));
                        let badge = mcp_failure_badge(&p.mcp);
                        if !badge.is_empty() {
                            spans.push(Span::styled(badge, Style::default().fg(theme.red)));
                        }
                        let (running, failed) = project_chat_counts(&overview, &p.id);
                        if running > 0 {
                            spans.push(Span::styled(
                                format!(" {running} running"),
                                Style::default().fg(theme.cyan),
                            ));
                        }
                        if failed > 0 {
                            spans.push(Span::styled(
                                format!(" {failed} failed"),
                                Style::default().fg(theme.red),
                            ));
                        }
                        let chat_ids = project_chat_ids(&overview, &p.id);
                        let breakdown = waiting_breakdown(&overview, |id| chat_ids.contains(id));
                        if let Some(text) = waiting_badge(&breakdown, wide) {
                            spans.push(Span::styled(
                                text,
                                Style::default()
                                    .fg(theme.yellow)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                        if let Some(text) = agents_waiting_badge(&breakdown) {
                            spans.push(Span::styled(text, Style::default().fg(theme.muted)));
                        }
                        if let Some(detail) = project_state_detail(&p.state) {
                            spans.push(Span::raw(format!(" {detail}")));
                        }
                    }
                    OverviewRow::Chat { chat, depth } => {
                        spans.push(Span::raw("  ".repeat(*depth as usize + 1)));
                        spans.push(Span::styled(
                            chat_state_label(&chat.state),
                            Style::default().fg(state_color(theme, chat_state_kind(&chat.state))),
                        ));
                        let ids = subtree_chat_ids(&rows, i);
                        let breakdown =
                            waiting_breakdown(&overview, |id| ids.iter().any(|x| **x == *id));
                        if let Some(text) = waiting_badge(&breakdown, wide) {
                            spans.push(Span::styled(
                                text,
                                Style::default()
                                    .fg(theme.yellow)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                        if let Some(text) = agents_waiting_badge(&breakdown) {
                            spans.push(Span::styled(text, Style::default().fg(theme.muted)));
                        }
                        if let Some(step) = &chat.step {
                            spans.push(Span::raw(format!(" {}", single_line(step))));
                        }
                        if chat.tasks_total > 0 {
                            spans.push(Span::raw(format!(
                                " {}/{}",
                                chat.tasks_done, chat.tasks_total
                            )));
                        }
                        if chat.queued > 0 {
                            spans.push(Span::raw(format!(" queued {}", chat.queued)));
                        }
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(
                            single_line(&chat.title).into_owned(),
                            Style::default().fg(theme.fg),
                        ));
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(
                            project_label(&overview, &chat.project, &dup_names),
                            Style::default().fg(theme.muted),
                        ));
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(
                            single_line(&chat.agent).into_owned(),
                            Style::default().fg(theme.muted),
                        ));
                        spans.push(Span::raw(format!(
                            " {} {}",
                            format_tokens(&chat.usage, chat.context_percent),
                            format_cost(chat.cost_usd, chat.cost_estimated),
                        )));
                        if let Some(detail) = chat_state_detail(&chat.state) {
                            spans.push(Span::raw(format!(" {detail}")));
                        }
                    }
                }
                Line::from(spans)
            })
            .collect();
        Paragraph::new(lines).render(area, buf);
        None
    }
}

impl OverviewView {
    pub(crate) fn dashboard() -> Self {
        OverviewView {
            selected: Selection::None,
            offset: 0,
            filter: None,
            displayed: None,
            marked: HashSet::new(),
        }
    }

    pub(crate) fn set_filter(&mut self, project: Option<ProjectId>) {
        self.filter = project;
    }

    pub(crate) fn selected_project(&self, overview: &Overview) -> Option<ProjectId> {
        let filtered = self.filtered_overview(overview);
        let rows = build_rows(&filtered);
        let idx = self.current_index(&rows)?;
        match &rows[idx] {
            OverviewRow::Project(p) => Some(p.id.clone()),
            OverviewRow::Chat { chat, .. } => Some(chat.project.clone()),
        }
    }

    pub(crate) fn target(&self, overview: &Overview) -> Option<ViewSpec> {
        let filtered = self.filtered_overview(overview);
        let rows = build_rows(&filtered);
        let idx = self.current_index(&rows)?;
        Some(row_target(&rows[idx]))
    }

    fn filtered_overview<'a>(&self, overview: &'a Overview) -> Cow<'a, Overview> {
        match &self.filter {
            None => Cow::Borrowed(overview),
            Some(project) => Cow::Owned(Overview {
                projects: overview
                    .projects
                    .iter()
                    .filter(|p| &p.id == project)
                    .cloned()
                    .collect(),
                chats: overview
                    .chats
                    .iter()
                    .filter(|c| &c.project == project)
                    .cloned()
                    .collect(),
                attention: overview
                    .attention
                    .iter()
                    .filter(|a| &a.project == project)
                    .cloned()
                    .collect(),
                terminals: overview
                    .terminals
                    .iter()
                    .filter(|t| t.project.as_ref() == Some(project))
                    .cloned()
                    .collect(),
            }),
        }
    }

    /// A pure lookup, used by `target`/`selected_project`: `None` falls back to the top
    /// row (nothing navigated yet), `At` resolves by stable id with no fallback, and
    /// `Disarmed` never resolves until a fresh navigation re-arms it.
    fn current_index(&self, rows: &[OverviewRow]) -> Option<usize> {
        match &self.selected {
            Selection::At(key) => rows.iter().position(|r| &row_key(r) == key),
            Selection::Disarmed => None,
            Selection::None => {
                if rows.is_empty() {
                    None
                } else {
                    Some(0)
                }
            }
        }
    }

    /// Same lookup as `current_index`, but disarms the selection when a previously
    /// tracked row has vanished from the snapshot (see `Selection::Disarmed`).
    fn revalidate(&mut self, rows: &[OverviewRow]) -> Option<usize> {
        if let Selection::At(key) = &self.selected {
            let idx = rows.iter().position(|r| &row_key(r) == key);
            if idx.is_none() {
                self.selected = Selection::Disarmed;
            }
            return idx;
        }
        self.current_index(rows)
    }

    fn select_index(&mut self, rows: &[OverviewRow], idx: usize) {
        if let Some(row) = rows.get(idx) {
            self.selected = Selection::At(row_key(row));
        }
    }

    fn toggle_mark(&mut self, cx: &mut Cx) {
        let rows = build_rows(&self.filtered_overview(cx.overview()));
        let Some(i) = self.revalidate(&rows) else {
            return;
        };
        let key = row_key(&rows[i]);
        if self.marked.remove(&key) {
            return;
        }
        let text = match &rows[i] {
            OverviewRow::Project(_) => {
                "Marked project and its chats (files on disk are kept): x deletes, d unmarks"
            }
            OverviewRow::Chat { .. } => "Marked chat: x deletes, d unmarks",
        };
        self.marked.insert(key);
        cx.act(Action::Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        });
    }

    fn delete_marked(&mut self, cx: &mut Cx) {
        let marked = std::mem::take(&mut self.marked);
        let overview = self.filtered_overview(cx.overview());
        let rows = build_rows(&overview);
        let doomed = doomed_rows(&rows, &marked);
        let actions: Vec<Action> = delete_requests(&rows, &overview, &doomed)
            .into_iter()
            .map(|req| Action::Request {
                req,
                then: Then::Nothing,
            })
            .collect();
        if actions.is_empty() {
            cx.act(Action::Notice {
                level: NoticeLevel::Info,
                text: "Nothing marked: d marks a project or chat for deletion".into(),
            });
            return;
        }

        let (mut projects, mut chats, mut terminals) = (0, 0, 0);
        for key in &doomed {
            if let RowKey::Project(id) = key {
                projects += 1;
                chats += running_chats(&overview, id);
                terminals += live_terminals(&overview, id);
            }
        }
        if chats == 0 && terminals == 0 {
            for action in actions {
                cx.act(action);
            }
            return;
        }
        let mut lines = vec![
            format!("Delete {} with all chats?", counted(projects, "project")),
            format!(
                "Stops {} and {}.",
                counted(chats, "running chat"),
                counted(terminals, "terminal")
            ),
        ];
        if terminals > 0 {
            lines.push("Unsaved Neovim edits are lost.".to_string());
        }
        lines.push("y: delete  n: cancel".to_string());
        cx.act(Action::Confirm {
            text: lines.join("\n"),
            yes: actions,
        });
    }

    fn clamp_offset(&mut self, selected: Option<usize>, total: usize, visible: usize) {
        if visible == 0 {
            return;
        }
        if total <= visible {
            self.offset = 0;
            return;
        }
        if let Some(sel) = selected {
            if sel < self.offset {
                self.offset = sel;
            } else if sel >= self.offset + visible {
                self.offset = sel + 1 - visible;
            }
        }
        self.offset = self.offset.min(total - visible);
    }

    /// Before the first render (`displayed` is `None`), falls back to a fresh lookup
    /// against the live snapshot for the current selection; this is the only case
    /// tests/pickers.rs exercises. After any render, `displayed` is authoritative and
    /// keyed per chat, so navigating since the last render still resolves correctly.
    fn approval_for_selection(&self, cx: &Cx) -> Option<AttentionId> {
        let overview = self.filtered_overview(cx.overview());
        let chat_id = self.selected_chat_id(&overview)?;
        match &self.displayed {
            Some(map) => map.get(&chat_id)?.approval.clone(),
            None => find_approval(&chat_id, &overview),
        }
    }

    fn question_for_selection(&self, cx: &Cx) -> Option<(AttentionId, Vec<QuestionOption>, bool)> {
        let overview = self.filtered_overview(cx.overview());
        let chat_id = self.selected_chat_id(&overview)?;
        match &self.displayed {
            Some(map) => map.get(&chat_id)?.question.clone(),
            None => find_question(&chat_id, &overview),
        }
    }

    fn selected_chat_id(&self, overview: &Overview) -> Option<ChatId> {
        match &self.selected {
            Selection::At(RowKey::Chat(id)) => Some(id.clone()),
            Selection::At(RowKey::Project(_)) | Selection::Disarmed => None,
            Selection::None => match build_rows(overview).into_iter().next()? {
                OverviewRow::Chat { chat, .. } => Some(chat.id),
                OverviewRow::Project(_) => None,
            },
        }
    }
}

fn send_decide_or_notice(cx: &mut Cx, id: AttentionId, decision: Decision) {
    if cx.overview().attention.iter().any(|item| item.id == id) {
        cx.request(ClientRequest::Decide { id, decision });
    } else {
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text: "That item was already resolved or replaced".into(),
        });
    }
}

fn answer_or_notice(
    cx: &mut Cx,
    id: AttentionId,
    options: Vec<QuestionOption>,
    allow_freeform: bool,
) {
    let current = cx.overview().attention.iter().find(|item| item.id == id);
    // A picker chooses exactly one item, so these are answered in the chat itself.
    let multiple_in = current.and_then(|item| match item.body {
        AttentionBody::Question { multiple: true, .. } => Some(item.chat.clone()),
        _ => None,
    });
    if let Some(chat) = multiple_in {
        cx.act(Action::Open {
            spec: ViewSpec::chat(&chat),
            place: Place::Current,
        });
        return;
    }
    if current.is_none() {
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text: "That item was already resolved or replaced".into(),
        });
        return;
    }
    if options.is_empty() {
        cx.act(Action::Prompt {
            label: "Answer".into(),
            initial: String::new(),
            run: Box::new(move |text| {
                vec![Action::Request {
                    req: ClientRequest::Decide {
                        id: id.clone(),
                        decision: Decision::Answer { text },
                    },
                    then: Then::Nothing,
                }]
            }),
        });
        return;
    }
    let mut items: Vec<PickItem> = options
        .iter()
        .map(|o| {
            let id = id.clone();
            let label = o.label.clone();
            PickItem {
                label: single_line(&o.label).into_owned(),
                detail: o.description.clone().unwrap_or_default(),
                actions: vec![Action::Request {
                    req: ClientRequest::Decide {
                        id,
                        decision: Decision::Answer { text: label },
                    },
                    then: Then::Nothing,
                }],
            }
        })
        .collect();
    if allow_freeform {
        let id = id.clone();
        items.push(PickItem {
            label: "Type your own answer".into(),
            detail: String::new(),
            actions: vec![Action::Prompt {
                label: "Answer".into(),
                initial: String::new(),
                run: Box::new(move |text| {
                    vec![Action::Request {
                        req: ClientRequest::Decide {
                            id,
                            decision: Decision::Answer { text },
                        },
                        then: Then::Nothing,
                    }]
                }),
            }],
        });
    }
    cx.act(Action::Pick {
        title: "Answer".into(),
        items,
    });
}

#[cfg(test)]
mod tests {
    use gakode_contracts::{ChatState, ChatSummary, ProjectState, ProjectSummary, Usage};
    use gakode_core::config::ModelRef;

    use super::*;

    fn chat(project: &ProjectId, id: &str, title: &str, state: ChatState) -> ChatSummary {
        ChatSummary {
            id: id.into(),
            project: project.clone(),
            parent: None,
            agent: "lead".into(),
            profile: "github".into(),
            model: ModelRef {
                provider: "github-copilot".into(),
                model: "gpt-6.3-astra".into(),
            },
            variant: None,
            title: title.into(),
            state,
            step: None,
            tasks_done: 0,
            tasks_total: 0,
            usage: Usage::default(),
            context_percent: None,
            context_tokens: None,
            context_limit: None,
            cost_usd: None,
            cost_estimated: false,
            auto_edit: false,
            allow_all: false,
            queued: 0,
            turn_started: None,
            worked_ms: 0,
            last_worked_ms: None,
            updated: 1,
        }
    }

    fn two_project_overview() -> (ProjectId, ProjectId, Overview) {
        let p1 = ProjectId::from("p-1");
        let p2 = ProjectId::from("p-2");
        let overview = Overview {
            projects: vec![
                ProjectSummary {
                    id: p1.clone(),
                    root: "/tmp/p1".into(),
                    name: "one".into(),
                    state: ProjectState::Ready,
                    jailed: true,
                    profile: "github".into(),
                    mcp: vec![],
                    warnings: vec![],
                    last_used: 1,
                },
                ProjectSummary {
                    id: p2.clone(),
                    root: "/tmp/p2".into(),
                    name: "two".into(),
                    state: ProjectState::Ready,
                    jailed: true,
                    profile: "github".into(),
                    mcp: vec![],
                    warnings: vec![],
                    last_used: 1,
                },
            ],
            chats: vec![
                chat(&p1, "c-1", "chat one", ChatState::Idle),
                chat(&p2, "c-2", "chat two", ChatState::Idle),
            ],
            attention: vec![],
            terminals: vec![],
        };
        (p1, p2, overview)
    }

    #[test]
    fn set_filter_restricts_rows_to_one_project() {
        let (p1, _p2, overview) = two_project_overview();
        let mut view = OverviewView::dashboard();
        view.set_filter(Some(p1.clone()));
        let filtered = view.filtered_overview(&overview);
        assert_eq!(filtered.projects.len(), 1);
        assert_eq!(filtered.projects[0].id, p1);
        assert_eq!(filtered.chats.len(), 1);
        assert_eq!(filtered.chats[0].project, p1);
    }

    #[test]
    fn selected_project_and_target_follow_the_stable_selection() {
        let (p1, _p2, overview) = two_project_overview();
        let mut view = OverviewView::dashboard();
        view.selected = Selection::At(RowKey::Chat(ChatId::from("c-1")));
        assert_eq!(view.selected_project(&overview), Some(p1));
        assert_eq!(
            view.target(&overview),
            Some(ViewSpec::chat(&ChatId::from("c-1")))
        );
    }

    #[test]
    fn target_disarms_when_the_filter_removes_the_selected_row() {
        let (_p1, p2, overview) = two_project_overview();
        let mut view = OverviewView::dashboard();
        view.selected = Selection::At(RowKey::Chat(ChatId::from("c-1")));
        view.set_filter(Some(p2));
        assert_eq!(view.target(&overview), None);
        assert_eq!(view.selected_project(&overview), None);
    }

    #[test]
    fn target_disarms_when_the_selected_chat_is_gone() {
        let (_p1, _p2, mut overview) = two_project_overview();
        let mut view = OverviewView::dashboard();
        view.selected = Selection::At(RowKey::Chat(ChatId::from("c-1")));
        overview.chats.retain(|c| c.id != ChatId::from("c-1"));
        assert_eq!(view.target(&overview), None);
    }

    #[test]
    fn a_fresh_view_with_no_navigation_defaults_to_the_top_row() {
        let (p1, _p2, overview) = two_project_overview();
        let view = OverviewView::dashboard();
        // Nothing has been navigated yet: `current_index`/`target` fall back to row 0
        // (the first project row here), matching a/d/A working without a prior j/k.
        assert_eq!(view.selected_project(&overview), Some(p1));
    }

    #[test]
    fn short_project_id_never_panics_on_a_multi_byte_boundary() {
        let id = ProjectId::from("p-日本語-project-long-id");
        // Must not panic slicing mid-character, and must stay within the original string.
        let short = short_project_id(&id);
        assert!(id.as_str().starts_with(short));
    }

    fn render_lines(
        view: &mut OverviewView,
        overview: &Overview,
        cols: u16,
        rows: u16,
    ) -> Vec<String> {
        let theme = gakode_tui::Theme::default();
        let area = Rect::new(0, 0, cols, rows);
        let mut buf = Buffer::empty(area);
        let cx = RenderCx {
            theme: &theme,
            focused: true,
            overview,
            now: 0,
        };
        view.render(area, &mut buf, &cx);
        (0..area.height)
            .map(|row| {
                (0..area.width)
                    .map(|col| {
                        buf.cell((area.x + col, area.y + row))
                            .map(|c| c.symbol())
                            .unwrap_or(" ")
                            .to_string()
                    })
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn render_disambiguates_duplicate_project_names_the_same_way_with_a_filter_active() {
        let p1 = ProjectId::from("p-1");
        let p2 = ProjectId::from("p-2");
        let overview = Overview {
            projects: vec![
                ProjectSummary {
                    id: p1.clone(),
                    root: "/tmp/p1".into(),
                    name: "worker".into(),
                    state: ProjectState::Ready,
                    jailed: true,
                    profile: "github".into(),
                    mcp: vec![],
                    warnings: vec![],
                    last_used: 0,
                },
                ProjectSummary {
                    id: p2.clone(),
                    root: "/tmp/p2".into(),
                    name: "worker".into(),
                    state: ProjectState::Ready,
                    jailed: true,
                    profile: "github".into(),
                    mcp: vec![],
                    warnings: vec![],
                    last_used: 0,
                },
            ],
            chats: vec![chat(&p1, "c-1", "chat one", ChatState::Idle)],
            attention: vec![],
            terminals: vec![],
        };

        let unfiltered = render_lines(&mut OverviewView::dashboard(), &overview, 100, 5);
        let unfiltered_line = unfiltered
            .iter()
            .find(|l| l.contains("chat one"))
            .expect("chat row");
        assert!(unfiltered_line.contains("worker (p-1)"));

        let mut filtered_view = OverviewView::dashboard();
        filtered_view.set_filter(Some(p1.clone()));
        let filtered = render_lines(&mut filtered_view, &overview, 100, 5);
        let filtered_line = filtered
            .iter()
            .find(|l| l.contains("chat one"))
            .expect("chat row");
        assert!(
            filtered_line.contains("worker (p-1)"),
            "the short id must still appear with a filter active, got: {filtered_line}"
        );
    }

    #[test]
    fn a_filter_on_a_missing_project_shows_unavailable_not_empty_when_others_exist() {
        let (_p1, _p2, overview) = two_project_overview();
        let mut view = OverviewView::dashboard();
        view.set_filter(Some(ProjectId::from("p-missing")));
        let lines = render_lines(&mut view, &overview, 80, 5);
        let joined = lines.join("");
        assert!(joined.contains("no longer available"), "got: {joined}");
        assert!(joined.contains("p shows all"), "got: {joined}");
        assert!(!joined.contains("no projects yet"), "got: {joined}");
    }

    #[test]
    fn a_filter_on_a_missing_project_still_names_it_unavailable_when_nothing_else_exists() {
        let mut view = OverviewView::dashboard();
        view.set_filter(Some(ProjectId::from("p-missing")));
        let lines = render_lines(&mut view, &Overview::default(), 80, 5);
        let joined = lines.join("");
        assert!(joined.contains("no longer available"), "got: {joined}");
    }

    #[test]
    fn project_chat_counts_exclude_idle_interrupted_and_failed_from_running() {
        let project = ProjectId::from("p-1");
        let overview = Overview {
            projects: vec![],
            chats: vec![
                chat(&project, "c-run", "running", ChatState::Thinking),
                chat(&project, "c-idle", "idle", ChatState::Idle),
                chat(&project, "c-int", "interrupted", ChatState::Interrupted),
                chat(
                    &project,
                    "c-fail",
                    "failed",
                    ChatState::Failed {
                        message: "boom".into(),
                    },
                ),
            ],
            attention: vec![],
            terminals: vec![],
        };
        let (running, failed) = project_chat_counts(&overview, &project);
        assert_eq!(running, 1, "only the actually-running chat counts");
        assert_eq!(failed, 1, "only the actually-failed chat counts");
    }
}
