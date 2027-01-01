use std::collections::HashMap;

use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, ToolContent, ToolResult, ToolStatus,
};
use gakode_core::{InputEvent, KeyCode, ProjectId, sanitize};
use gakode_git::{self as git, LineKind};
use gakode_highlight::{CodeLine, DiffHighlight, diff_line, extend_tint};
use gakode_tui::{Action, Capture, Cx, Handled, RenderCx, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use serde_json::{Value, json};

pub fn register(r: &mut gakode_tui::Registry) {
    r.view("pr-review", create);
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let project = arg
        .get("project")
        .and_then(|v| serde_json::from_value::<ProjectId>(v.clone()).ok());
    let repo = arg
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let number = arg
        .get("number")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or_default();
    Box::new(ReviewView::new(project, repo, number))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Side {
    Left,
    Right,
}

impl Side {
    fn as_str(self) -> &'static str {
        match self {
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::Left => "L",
            Self::Right => "R",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct DraftComment {
    path: String,
    line: u32,
    side: Side,
    body: String,
}

#[derive(Clone, Debug)]
struct HunkTarget {
    path: String,
    line: u32,
    side: Side,
}

#[derive(Clone, Debug)]
struct TargetRef {
    row: usize,
    hunk_index: usize,
    target: HunkTarget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowKind {
    File,
    Hunk,
    Context,
    Added,
    Removed,
    Meta,
}

#[derive(Clone, Debug)]
struct DiffRow {
    kind: RowKind,
    prefix: String,
    text: String,
    code: Option<CodeLine>,
}

#[derive(Clone, Debug)]
struct Hunk {
    header: String,
}

#[derive(Clone, Debug)]
enum ReqKind {
    LoadView,
    LoadDiff { expected_head: String },
    VerifyLoadedHead { expected_head: String },
    ValidateHeadBeforeSubmit(Submission),
    SubmitReview(Submission),
}

#[derive(Clone, Debug)]
struct Submission {
    intent: SubmitIntent,
    head: String,
    draft_count: usize,
}

#[derive(Clone, Debug)]
struct DraftReviewState {
    submission: Submission,
    scroll: usize,
    max_scroll: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SubmitIntent {
    Comment,
    Approve,
    RequestChanges,
}

impl SubmitIntent {
    fn event(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }

    fn default_body(self) -> &'static str {
        match self {
            Self::Comment => "Submitting review comments.",
            Self::Approve => "Approved.",
            Self::RequestChanges => "Requesting changes.",
        }
    }
}

#[derive(Default)]
struct LoadState {
    head: Option<String>,
    diff: Option<LoadedDiff>,
    verifying_head: bool,
    failed: bool,
}

#[derive(Clone, Debug)]
struct LoadedDiff {
    hunks: Vec<Hunk>,
    rows: Vec<DiffRow>,
    targets: Vec<TargetRef>,
}

pub struct ReviewView {
    project: Option<ProjectId>,
    repo: String,
    number: u32,
    shown_head: Option<String>,
    diff_ready: bool,
    load: LoadState,
    hunks: Vec<Hunk>,
    rows: Vec<DiffRow>,
    targets: Vec<TargetRef>,
    selected_target: usize,
    drafts: HashMap<String, Vec<DraftComment>>,
    pending: HashMap<u64, ReqKind>,
    status: String,
    nav_prefix: Option<char>,
    draft_review: Option<DraftReviewState>,
}

impl ReviewView {
    fn new(project: Option<ProjectId>, repo: String, number: u32) -> Self {
        Self {
            project,
            repo,
            number,
            shown_head: None,
            diff_ready: false,
            load: LoadState::default(),
            hunks: Vec::new(),
            rows: Vec::new(),
            targets: Vec::new(),
            selected_target: 0,
            drafts: HashMap::new(),
            pending: HashMap::new(),
            status: String::new(),
            nav_prefix: None,
            draft_review: None,
        }
    }

    fn req_tool(&mut self, cx: &mut Cx, tool: &str, args: Value, kind: ReqKind) {
        let preferred = self.project.as_ref();
        let Some(project) = cx
            .overview()
            .projects
            .iter()
            .filter(|p| p.state.is_ready() && p.mcp.iter().any(|s| s.name == "gh" && s.ok))
            .min_by_key(|p| Some(&p.id) != preferred)
        else {
            self.status = "No ready project with gh MCP server".into();
            return;
        };
        let tag = cx.request(ClientRequest::ProjectTool {
            project: project.id.clone(),
            tool: tool.to_string(),
            args,
        });
        self.pending.insert(tag, kind);
    }

    fn reload(&mut self, cx: &mut Cx) {
        self.pending
            .retain(|_, kind| matches!(kind, ReqKind::SubmitReview(_)));
        self.shown_head = None;
        self.diff_ready = false;
        self.hunks.clear();
        self.rows.clear();
        self.targets.clear();
        self.selected_target = 0;
        self.load = LoadState::default();
        self.draft_review = None;
        self.status = "loading pull request review...".into();
        self.req_tool(
            cx,
            "gh__pr_view",
            json!({ "repo": self.repo.clone(), "number": self.number }),
            ReqKind::LoadView,
        );
    }

    fn current_hunk_index(&self) -> Option<usize> {
        self.targets.get(self.selected_target).map(|t| t.hunk_index)
    }

    fn next_hunk(&mut self) {
        let Some(current_hunk) = self.current_hunk_index() else {
            self.selected_target = 0;
            return;
        };
        if let Some((idx, _)) = self
            .targets
            .iter()
            .enumerate()
            .find(|(_, t)| t.hunk_index > current_hunk)
        {
            self.selected_target = idx;
        } else {
            self.selected_target = 0;
        }
    }

    fn prev_hunk(&mut self) {
        let Some(current_hunk) = self.current_hunk_index() else {
            self.selected_target = 0;
            return;
        };
        if let Some((idx, _)) = self
            .targets
            .iter()
            .enumerate()
            .rev()
            .find(|(_, t)| t.hunk_index < current_hunk)
        {
            self.selected_target = idx;
        } else {
            self.selected_target = self.targets.len().saturating_sub(1);
        }
    }

    fn next_target(&mut self) {
        if self.targets.is_empty() {
            self.selected_target = 0;
            return;
        }
        self.selected_target = (self.selected_target + 1).min(self.targets.len() - 1);
    }

    fn prev_target(&mut self) {
        if self.targets.is_empty() {
            self.selected_target = 0;
            return;
        }
        self.selected_target = self.selected_target.saturating_sub(1);
    }

    fn open_submit_review(&mut self, cx: &mut Cx) {
        let Some(head) = self.shown_head.clone() else {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "cannot submit review before loading the PR head".into(),
            });
            return;
        };
        let draft_count = self.drafts.get(&head).map_or(0, Vec::len);
        if draft_count == 0 || !self.pending.is_empty() {
            return;
        }
        self.draft_review = Some(DraftReviewState {
            submission: Submission {
                intent: SubmitIntent::Comment,
                head,
                draft_count,
            },
            scroll: 0,
            max_scroll: usize::MAX,
        });
    }

    fn submit(&mut self, intent: SubmitIntent, cx: &mut Cx) {
        let Some(head) = self.shown_head.clone() else {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "cannot submit review before loading the PR head".into(),
            });
            return;
        };
        if !self.diff_ready {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "cannot submit review before loading a complete verified diff".into(),
            });
            return;
        }
        let draft_count = self.drafts.get(&head).map_or(0, Vec::len);
        if !self.pending.is_empty() || (intent == SubmitIntent::Comment && draft_count == 0) {
            return;
        }
        self.req_tool(
            cx,
            "gh__pr_view",
            json!({ "repo": self.repo.clone(), "number": self.number }),
            ReqKind::ValidateHeadBeforeSubmit(Submission {
                intent,
                head,
                draft_count,
            }),
        );
    }

    fn send_review(&mut self, submission: Submission, cx: &mut Cx) {
        let comments = self
            .drafts
            .get(&submission.head)
            .into_iter()
            .flatten()
            .take(submission.draft_count)
            .map(|d| {
                let mut value = json!({
                    "path": d.path,
                    "line": d.line,
                    "body": d.body,
                });
                if d.side == Side::Left
                    && let Some(map) = value.as_object_mut()
                {
                    map.insert(
                        "side".to_string(),
                        Value::String(d.side.as_str().to_string()),
                    );
                }
                value
            })
            .collect::<Vec<_>>();

        let mut args = json!({
            "repo": self.repo.clone(),
            "number": self.number,
            "commitId": submission.head,
            "event": submission.intent.event(),
            "body": submission.intent.default_body(),
        });
        if !comments.is_empty()
            && let Some(map) = args.as_object_mut()
        {
            map.insert("comments".into(), Value::Array(comments));
        }

        self.req_tool(cx, "gh__pr_review", args, ReqKind::SubmitReview(submission));
    }

    fn current_target(&self) -> Option<HunkTarget> {
        self.targets
            .get(self.selected_target)
            .map(|t| t.target.clone())
    }

    fn add_draft(&mut self, path: String, line: u32, side: Side, body: String) {
        let Some(head) = self.shown_head.clone() else {
            return;
        };
        let drafts = self.drafts.entry(head).or_default();
        drafts.push(DraftComment {
            path,
            line,
            side,
            body,
        });
        self.status = format!("{} draft(s) queued", drafts.len());
    }

    fn begin_verify_loaded_head(&mut self, expected_head: String, cx: &mut Cx) {
        if self.load.failed || self.load.verifying_head {
            return;
        }
        self.load.verifying_head = true;
        self.req_tool(
            cx,
            "gh__pr_view",
            json!({ "repo": self.repo.clone(), "number": self.number }),
            ReqKind::VerifyLoadedHead { expected_head },
        );
    }

    fn apply_loaded_diff(&mut self, head: &str) {
        if let Some(loaded) = self.load.diff.clone() {
            self.hunks = loaded.hunks;
            self.rows = loaded.rows;
            self.targets = loaded.targets;
            if self.targets.is_empty() {
                self.selected_target = 0;
            } else if self.selected_target >= self.targets.len() {
                self.selected_target = self.targets.len() - 1;
            }
            self.shown_head = Some(head.to_string());
            self.diff_ready = true;
            self.status = format!("head {head}");
        }
    }
}

impl View for ReviewView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "pr-review".into(),
            arg: json!({
                "project": self.project.clone(),
                "repo": self.repo.clone(),
                "number": self.number,
            }),
        }
    }

    fn title(&self) -> String {
        format!("Review {}/#{}", sanitize(&self.repo), self.number)
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        self.reload(cx);
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            self.nav_prefix = None;
            return Handled::No;
        };

        if let Some(review) = self.draft_review.as_mut() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.draft_review = None;
                    return Handled::Yes;
                }
                KeyCode::Enter | KeyCode::Char('s') => {
                    let submission = review.submission.clone();
                    self.draft_review = None;
                    self.submit(submission.intent, cx);
                    return Handled::Yes;
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    review.scroll = review.scroll.saturating_add(1).min(review.max_scroll);
                    return Handled::Yes;
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    review.scroll = review.scroll.saturating_sub(1);
                    return Handled::Yes;
                }
                KeyCode::PageDown => {
                    review.scroll = review.scroll.saturating_add(10).min(review.max_scroll);
                    return Handled::Yes;
                }
                KeyCode::PageUp => {
                    review.scroll = review.scroll.saturating_sub(10);
                    return Handled::Yes;
                }
                _ => return Handled::Yes,
            }
        }

        match key.code {
            KeyCode::Esc => {
                self.nav_prefix = None;
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            KeyCode::Char(']') => {
                self.nav_prefix = Some(']');
                Handled::Yes
            }
            KeyCode::Char('[') => {
                self.nav_prefix = Some('[');
                Handled::Yes
            }
            KeyCode::Char('j') => {
                self.nav_prefix = None;
                self.next_target();
                Handled::Yes
            }
            KeyCode::Char('k') => {
                self.nav_prefix = None;
                self.prev_target();
                Handled::Yes
            }
            KeyCode::Char('h') => {
                let prefix = self.nav_prefix.take();
                match prefix {
                    Some(']') => {
                        self.next_hunk();
                        Handled::Yes
                    }
                    Some('[') => {
                        self.prev_hunk();
                        Handled::Yes
                    }
                    _ => Handled::No,
                }
            }
            KeyCode::Char('c') => {
                self.nav_prefix = None;
                self.command("pr.review.comment", cx)
            }
            KeyCode::Char('C') => {
                self.nav_prefix = None;
                self.command("pr.review.submit", cx)
            }
            KeyCode::Char('a') => {
                self.nav_prefix = None;
                self.command("pr.review.approve", cx)
            }
            KeyCode::Char('r') => {
                self.nav_prefix = None;
                self.command("pr.review.request-changes", cx)
            }
            _ => {
                self.nav_prefix = None;
                Handled::No
            }
        }
    }

    fn command(&mut self, id: &str, cx: &mut Cx) -> Handled {
        match id {
            "pr.review.reload" => {
                self.reload(cx);
                Handled::Yes
            }
            "pr.review.next-hunk" => {
                self.next_hunk();
                Handled::Yes
            }
            "pr.review.prev-hunk" => {
                self.prev_hunk();
                Handled::Yes
            }
            "pr.review.comment" => {
                if let (Some(target), Some(head)) = (self.current_target(), self.shown_head.clone())
                {
                    cx.act(Action::Prompt {
                        label: "Draft inline comment".into(),
                        initial: String::new(),
                        run: Box::new(move |text| {
                            vec![Action::Message {
                                value: json!({
                                    "head": head,
                                    "add_draft": {
                                        "path": target.path,
                                        "line": target.line,
                                        "side": target.side.as_str(),
                                        "body": text,
                                    }
                                }),
                            }]
                        }),
                    });
                }
                Handled::Yes
            }
            "pr.review.submit" => {
                self.open_submit_review(cx);
                Handled::Yes
            }
            "pr.review.approve" => {
                cx.act(Action::Confirm {
                    text: "Approve this pull request?".into(),
                    yes: vec![Action::Message {
                        value: json!({ "submit": "approve", "head": self.shown_head }),
                    }],
                });
                Handled::Yes
            }
            "pr.review.request-changes" => {
                cx.act(Action::Confirm {
                    text: "Request changes on this pull request?".into(),
                    yes: vec![Action::Message {
                        value: json!({ "submit": "request_changes", "head": self.shown_head }),
                    }],
                });
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn message(&mut self, value: Value, cx: &mut Cx) {
        if value.get("head").and_then(Value::as_str) != self.shown_head.as_deref() {
            return;
        }
        if let Some(add) = value.get("add_draft") {
            let path = add
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let line = add
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or_default();
            let side = match add.get("side").and_then(Value::as_str) {
                Some("LEFT") => Side::Left,
                _ => Side::Right,
            };
            let body = add
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !path.is_empty() && line > 0 && !body.is_empty() {
                self.add_draft(path, line, side, body);
            }
            return;
        }

        if let Some(submit) = value.get("submit").and_then(Value::as_str) {
            let intent = match submit {
                "comment" => Some(SubmitIntent::Comment),
                "approve" => Some(SubmitIntent::Approve),
                "request_changes" => Some(SubmitIntent::RequestChanges),
                _ => None,
            };
            if let Some(intent) = intent {
                self.submit(intent, cx);
            }
        }
    }

    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        let Some(kind) = self.pending.remove(&tag) else {
            return;
        };

        let ClientResult::Ok {
            value: ClientResponse::Tool { result: tool },
        } = result
        else {
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: "review request failed".into(),
            });
            return;
        };

        let text = first_text(tool).unwrap_or_default();
        let envelope = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);

        if matches!(kind, ReqKind::SubmitReview(_)) {
            if tool.status != ToolStatus::Ok
                || envelope.get("status").and_then(Value::as_str) != Some("ok")
            {
                cx.act(Action::Notice {
                    level: NoticeLevel::Error,
                    text: "gh review request failed".into(),
                });
                return;
            }
        } else if tool.status != ToolStatus::Ok {
            let detail = first_text(tool).unwrap_or_else(|| "tool call failed".into());
            cx.act(Action::Notice {
                level: NoticeLevel::Error,
                text: sanitize(&detail).into_owned(),
            });
            if matches!(
                kind,
                ReqKind::LoadView | ReqKind::LoadDiff { .. } | ReqKind::VerifyLoadedHead { .. }
            ) {
                self.diff_ready = false;
                self.load.failed = true;
            }
            return;
        }

        match kind {
            ReqKind::LoadView => {
                if let Some(head) = parse_head(&envelope) {
                    self.load.head = Some(head.clone());
                    self.req_tool(
                        cx,
                        "gh__pr_diff",
                        json!({ "repo": self.repo.clone(), "number": self.number }),
                        ReqKind::LoadDiff {
                            expected_head: head,
                        },
                    );
                } else {
                    self.diff_ready = false;
                    self.load.failed = true;
                    self.status = "could not parse PR head".into();
                }
            }
            ReqKind::LoadDiff { expected_head } => match parse_loaded_diff(&text) {
                Ok(diff) => {
                    if self.load.head.as_deref() != Some(expected_head.as_str()) {
                        self.diff_ready = false;
                        self.load.failed = true;
                        self.status =
                            "pull request head moved while loading; reload required".into();
                        return;
                    }
                    self.load.diff = Some(diff);
                    self.begin_verify_loaded_head(expected_head, cx);
                }
                Err(err) => {
                    self.diff_ready = false;
                    self.load.failed = true;
                    self.status = err;
                }
            },
            ReqKind::VerifyLoadedHead { expected_head } => {
                self.load.verifying_head = false;
                let Some(current_head) = parse_head(&envelope) else {
                    self.diff_ready = false;
                    self.load.failed = true;
                    self.status = "could not verify current PR head".into();
                    return;
                };
                if current_head != expected_head {
                    self.diff_ready = false;
                    self.load.failed = true;
                    self.shown_head = None;
                    self.hunks.clear();
                    self.rows.clear();
                    self.targets.clear();
                    self.status = "pull request head moved while loading; reload required".into();
                    return;
                }
                self.apply_loaded_diff(&expected_head);
            }
            ReqKind::ValidateHeadBeforeSubmit(submission) => {
                let Some(current_head) = parse_head(&envelope) else {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Error,
                        text: "could not verify current PR head".into(),
                    });
                    return;
                };
                if current_head != submission.head {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Warn,
                        text: "pull request head moved; reloading without applying old drafts"
                            .into(),
                    });
                    self.reload(cx);
                    return;
                }
                self.send_review(submission, cx);
            }
            ReqKind::SubmitReview(submission) => {
                if let Some(drafts) = self.drafts.get_mut(&submission.head) {
                    drafts.drain(..submission.draft_count);
                }
                self.status = match submission.intent {
                    SubmitIntent::Comment => "review submitted".into(),
                    SubmitIntent::Approve => "review approved".into(),
                    SubmitIntent::RequestChanges => "changes requested".into(),
                };
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        if let Some(review) = self.draft_review.as_mut() {
            if area.is_empty() {
                return None;
            }
            let lines = format_draft_review(
                self.drafts
                    .get(&review.submission.head)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                cx,
            );
            let rows = wrap_draft_lines(lines, usize::from(area.width));
            review.max_scroll = rows.len().saturating_sub(usize::from(area.height));
            review.scroll = review.scroll.min(review.max_scroll);
            for (row, rect) in rows.into_iter().skip(review.scroll).zip(area.rows()) {
                row.render(rect, buf);
            }
            return None;
        }

        let mut header_lines = Vec::new();
        header_lines.push(Line::styled(
            format!("{} #{}", sanitize(&self.repo), self.number),
            Style::default()
                .fg(cx.theme.white)
                .add_modifier(Modifier::BOLD),
        ));
        let head = self.shown_head.as_deref().unwrap_or("(unknown)");
        header_lines.push(Line::styled(
            format!("shown head: {}", sanitize(head)),
            Style::default().fg(cx.theme.cyan),
        ));
        header_lines.push(Line::styled(
            format!("drafts: {}", self.drafts.get(head).map_or(0, Vec::len)),
            Style::default().fg(cx.theme.yellow),
        ));
        if let Some(current_hunk) = self
            .current_hunk_index()
            .and_then(|idx| self.hunks.get(idx))
        {
            header_lines.push(Line::styled(
                format!("selected: {}", sanitize(&current_hunk.header)),
                Style::default().fg(cx.theme.light_blue),
            ));
        }
        if !self.status.is_empty() {
            header_lines.push(Line::styled(
                sanitize(&self.status).into_owned(),
                Style::default().fg(cx.theme.muted),
            ));
        }
        header_lines.push(Line::raw(""));
        let diff_offset = header_lines.len();
        let scroll = scroll_offset(area, diff_offset, &self.targets, self.selected_target);
        let virtual_len = self.rows.len().max(1);
        let (start, header_end, row_start, row_end) =
            visible_window(scroll, area.height, diff_offset, virtual_len);

        let mut window: Vec<Line<'static>> = if start < header_end {
            header_lines.drain(start..header_end).collect()
        } else {
            Vec::new()
        };

        if self.rows.is_empty() {
            if row_start < row_end {
                window.push(Line::styled(
                    "no diff hunks loaded",
                    Style::default().fg(cx.theme.muted),
                ));
            }
        } else {
            let selected_row = self.targets.get(self.selected_target).map(|t| t.row);
            for (idx, row) in self.rows.iter().enumerate().take(row_end).skip(row_start) {
                let selected = selected_row == Some(idx);
                window.push(render_diff_row(row, selected, cx.theme));
            }
        }

        Paragraph::new(window).render(area, buf);
        extend_tint(area, buf, cx.theme);
        None
    }
}

fn first_text(result: &ToolResult) -> Option<String> {
    result.content.iter().find_map(|c| match c {
        ToolContent::Text { text } => Some(text.clone()),
        ToolContent::Image { .. } => None,
    })
}

fn parse_head(json: &Value) -> Option<String> {
    for key_path in [
        &["data", "headRefOid"][..],
        &["headRefOid"][..],
        &["data", "head", "oid"][..],
        &["head", "oid"][..],
        &["data", "head", "sha"][..],
        &["head", "sha"][..],
    ] {
        let mut cur = json;
        let mut found = true;
        for key in key_path {
            let Some(next) = cur.get(*key) else {
                found = false;
                break;
            };
            cur = next;
        }
        if found
            && let Some(head) = cur.as_str()
            && !head.is_empty()
        {
            return Some(head.to_string());
        }
    }
    None
}

fn parse_diff_text(value: &Value) -> Option<&str> {
    ["/stdout/text", "/data/diff", "/diff", "/stdout"]
        .into_iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_str))
}

fn parse_loaded_diff(text: &str) -> Result<LoadedDiff, String> {
    if let Ok(envelope) = serde_json::from_str::<Value>(text)
        && envelope != Value::Null
    {
        if envelope.get("status").is_some()
            && envelope.get("status").and_then(Value::as_str) != Some("ok")
        {
            return Err("gh diff request failed".into());
        }
        if envelope.pointer("/stdout/truncated") == Some(&Value::Bool(true)) {
            return Err("diff output truncated; reload and retry".into());
        }
        if envelope
            .pointer("/stdout/discardedBytes")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
        {
            return Err("diff output incomplete; reload and retry".into());
        }
        if envelope.get("error").is_some_and(|value| !value.is_null()) {
            return Err("gh diff request failed".into());
        }
        let diff_text =
            parse_diff_text(&envelope).ok_or_else(|| "missing diff text".to_string())?;
        return build_loaded_diff(diff_text);
    }

    build_loaded_diff(text)
}

fn build_loaded_diff(diff_text: &str) -> Result<LoadedDiff, String> {
    let files = git::parse_diff(diff_text).map_err(|err| err.to_string())?;
    let highlight = DiffHighlight::new(&files);
    let mut hunks = Vec::new();
    let mut rows = Vec::new();
    let mut targets = Vec::new();

    for (file_idx, file) in files.into_iter().enumerate() {
        let path = file
            .new_path
            .clone()
            .or(file.old_path.clone())
            .unwrap_or_else(|| "/dev/null".to_string());
        rows.push(DiffRow {
            kind: RowKind::File,
            prefix: String::new(),
            text: format!("file: {path}"),
            code: None,
        });

        if file.binary {
            rows.push(DiffRow {
                kind: RowKind::Meta,
                prefix: String::new(),
                text: "  [binary diff]".into(),
                code: None,
            });
            continue;
        }

        for (hunk_idx, hunk) in file.hunks.into_iter().enumerate() {
            let hunk_index = hunks.len();
            hunks.push(Hunk {
                header: format!("{path} {}", hunk.header),
            });
            rows.push(DiffRow {
                kind: RowKind::Hunk,
                prefix: String::new(),
                text: format!("  {}", hunk.header),
                code: None,
            });

            for (line_idx, line) in hunk.lines.into_iter().enumerate() {
                let code = highlight.line(file_idx, hunk_idx, line_idx).cloned();
                match line.kind {
                    LineKind::Context => {
                        rows.push(DiffRow {
                            kind: RowKind::Context,
                            prefix: format!(
                                "    {:>5} {:>5} ",
                                line.old.unwrap_or_default(),
                                line.new.unwrap_or_default()
                            ),
                            text: sanitize(&line.text).into_owned(),
                            code,
                        });
                    }
                    LineKind::Added => {
                        let row = rows.len();
                        let line_no = line.new.unwrap_or_default();
                        rows.push(DiffRow {
                            kind: RowKind::Added,
                            prefix: format!("    {} {:>5} ", Side::Right.marker(), line_no),
                            text: sanitize(&line.text).into_owned(),
                            code,
                        });
                        if line_no > 0 {
                            targets.push(TargetRef {
                                row,
                                hunk_index,
                                target: HunkTarget {
                                    path: path.clone(),
                                    line: line_no,
                                    side: Side::Right,
                                },
                            });
                        }
                    }
                    LineKind::Removed => {
                        let row = rows.len();
                        let line_no = line.old.unwrap_or_default();
                        rows.push(DiffRow {
                            kind: RowKind::Removed,
                            prefix: format!("    {} {:>5} ", Side::Left.marker(), line_no),
                            text: sanitize(&line.text).into_owned(),
                            code,
                        });
                        if line_no > 0 {
                            targets.push(TargetRef {
                                row,
                                hunk_index,
                                target: HunkTarget {
                                    path: path.clone(),
                                    line: line_no,
                                    side: Side::Left,
                                },
                            });
                        }
                    }
                    LineKind::NoNewline => {
                        rows.push(DiffRow {
                            kind: RowKind::Meta,
                            prefix: String::new(),
                            text: format!("    {}", line.text),
                            code: None,
                        });
                    }
                }
            }
        }
    }

    Ok(LoadedDiff {
        hunks,
        rows,
        targets,
    })
}

fn scroll_offset(
    area: Rect,
    diff_offset: usize,
    targets: &[TargetRef],
    selected_target: usize,
) -> usize {
    if area.height == 0 {
        return 0;
    }
    let Some(target) = targets.get(selected_target) else {
        return 0;
    };
    let viewport = usize::from(area.height);
    let selected_line = diff_offset + target.row;
    if selected_line < viewport {
        return 0;
    }
    let margin = viewport / 3;
    selected_line.saturating_sub(margin)
}

fn render_diff_row(row: &DiffRow, selected: bool, theme: &gakode_tui::Theme) -> Line<'static> {
    let marker = if selected { ">" } else { " " };
    let line_kind = match row.kind {
        RowKind::Added => Some(LineKind::Added),
        RowKind::Removed => Some(LineKind::Removed),
        RowKind::Context => Some(LineKind::Context),
        RowKind::File | RowKind::Hunk | RowKind::Meta => None,
    };

    let Some(line_kind) = line_kind else {
        let mut style = match row.kind {
            RowKind::File => Style::default().fg(theme.white),
            RowKind::Hunk => Style::default().fg(theme.blue),
            _ => Style::default().fg(theme.muted),
        };
        if selected {
            style = style.bg(theme.line).add_modifier(Modifier::BOLD);
        }
        return Line::styled(format!("{marker} {}", sanitize(&row.text)), style);
    };

    let prefix = format!("{marker} {}", row.prefix);
    let mut line = diff_line(&prefix, line_kind, &row.text, row.code.as_ref(), theme);
    if selected {
        line.spans = line
            .spans
            .into_iter()
            .map(|span| {
                Span::styled(
                    span.content,
                    span.style.bg(theme.line).add_modifier(Modifier::BOLD),
                )
            })
            .collect();
    }
    line
}

/// Returns `(start, header_end, row_start, row_end)`: the absolute logical line to start
/// drawing at, how far into `header_len` that window still covers, and which row indices
/// (of up to `virtual_len`) fall in the rest of the window.
fn visible_window(
    viewport: usize,
    height: u16,
    header_len: usize,
    virtual_len: usize,
) -> (usize, usize, usize, usize) {
    let visible = usize::from(height);
    let total = header_len + virtual_len;
    let start = viewport.min(total.saturating_sub(1));
    let end = (start + visible).min(total);
    let header_end = header_len.min(end);
    let row_start = start.saturating_sub(header_len).min(virtual_len);
    let row_end = end.saturating_sub(header_len).min(virtual_len);
    (start, header_end, row_start, row_end)
}

fn wrap_draft_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for line in lines {
        let mut row = String::new();
        let mut columns = 0;
        let mut word_break = None;
        for grapheme in line.styled_graphemes(Style::default()) {
            let symbol = grapheme.symbol;
            let cells = Span::raw(symbol).width();
            while !row.is_empty() && columns + cells > width {
                let (end, used) = word_break
                    .take()
                    .filter(|&(end, _)| !row[..end].trim().is_empty())
                    .unwrap_or((row.len(), columns));
                let rest = row.split_off(end);
                rows.push(Line::styled(row, line.style));
                row = rest;
                columns -= used;
            }
            row.push_str(symbol);
            columns += cells;
            if symbol == " " {
                word_break = Some((row.len(), columns));
            }
        }
        rows.push(Line::styled(row, line.style));
    }
    rows
}

fn format_draft_review(drafts: &[DraftComment], cx: &RenderCx<'_>) -> Vec<Line<'static>> {
    let mut out = vec![
        Line::styled(
            format!("Submit {} draft comment(s)", drafts.len()),
            Style::default()
                .fg(cx.theme.white)
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            "Enter/s submit · Esc/q cancel · j/k scroll".to_string(),
            Style::default().fg(cx.theme.muted),
        ),
        Line::raw(""),
    ];

    for (idx, draft) in drafts.iter().enumerate() {
        out.push(Line::styled(
            format!(
                "[{}] {}:{} {}",
                idx + 1,
                sanitize(&draft.path),
                draft.line,
                draft.side.as_str()
            ),
            Style::default().fg(cx.theme.light_blue),
        ));
        for body_line in draft.body.lines() {
            out.push(Line::styled(
                format!("  {}", sanitize(body_line)),
                Style::default().fg(cx.theme.fg),
            ));
        }
        if draft.body.lines().next().is_none() {
            out.push(Line::styled(
                "  ".to_string(),
                Style::default().fg(cx.theme.fg),
            ));
        }
        out.push(Line::raw(""));
    }

    out
}

trait ProjectStateExt {
    fn is_ready(&self) -> bool;
}

impl ProjectStateExt for gakode_contracts::ProjectState {
    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gakode_contracts::Overview;
    use gakode_highlight::settle;
    use gakode_tui::{RenderCx, Theme};
    use ratatui::buffer::Buffer;

    fn render_cx<'a>(theme: &'a Theme, overview: &'a Overview) -> RenderCx<'a> {
        RenderCx {
            theme,
            focused: true,
            overview,
            now: 0,
        }
    }

    #[test]
    fn highlight_git_review_unselected_added_and_removed_rows_are_tinted_with_signed_colours() {
        let mut view = ReviewView::new(None, "o/r".to_string(), 1);
        let removed_prefix = "    L     1 ".to_string();
        let added_prefix = "    R     2 ".to_string();
        view.rows = vec![
            DiffRow {
                kind: RowKind::Removed,
                prefix: removed_prefix.clone(),
                text: "old".to_string(),
                code: None,
            },
            DiffRow {
                kind: RowKind::Added,
                prefix: added_prefix.clone(),
                text: "new".to_string(),
                code: None,
            },
            DiffRow {
                kind: RowKind::Context,
                prefix: "    2 2 ".to_string(),
                text: "keep".to_string(),
                code: None,
            },
        ];
        view.targets = vec![TargetRef {
            row: 2,
            hunk_index: 0,
            target: HunkTarget {
                path: "f".to_string(),
                line: 2,
                side: Side::Right,
            },
        }];
        view.selected_target = 0;

        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview);
        let area = Rect::new(0, 0, 20, 10);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        let marker = " ";
        let removed_sign_col = format!("{marker} {removed_prefix}").chars().count() as u16;
        let removed_sign = buf.cell((removed_sign_col, 4)).expect("cell exists");
        assert_eq!(removed_sign.symbol(), "-");
        assert_eq!(removed_sign.fg, theme.red);
        assert_eq!(
            buf.cell((19, 4)).expect("cell exists").bg,
            theme.diff_removed_bg
        );

        let added_sign_col = format!("{marker} {added_prefix}").chars().count() as u16;
        let added_sign = buf.cell((added_sign_col, 5)).expect("cell exists");
        assert_eq!(added_sign.symbol(), "+");
        assert_eq!(added_sign.fg, theme.green);
        assert_eq!(
            buf.cell((19, 5)).expect("cell exists").bg,
            theme.diff_added_bg
        );
    }

    #[test]
    fn highlight_git_review_real_diff_colours_rows_and_selection_beats_the_tint() {
        let diff_text = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,2 +1,2 @@\n",
            "-old\n",
            "+fn main() {}\n",
            " let x = 1;\n",
        );
        let loaded = build_loaded_diff(diff_text).expect("valid diff");
        settle();

        let mut view = ReviewView::new(None, "o/r".to_string(), 1);
        view.hunks = loaded.hunks;
        view.rows = loaded.rows;
        let added_row = view
            .rows
            .iter()
            .position(|row| row.kind == RowKind::Added)
            .expect("added row");
        view.targets = loaded.targets;
        view.selected_target = view
            .targets
            .iter()
            .position(|t| t.row == added_row)
            .expect("added row has a target");

        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview);
        let area = Rect::new(0, 0, 40, 20);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        let find_cell = |needle: &str| {
            for y in 0..area.height {
                for x in 0..area.width.saturating_sub(needle.len() as u16) {
                    let text: String = (0..needle.len() as u16)
                        .filter_map(|o| buf.cell((x + o, y)).map(|c| c.symbol().to_string()))
                        .collect();
                    if text == needle {
                        return Some((x, y));
                    }
                }
            }
            None
        };

        let (fx, fy) = find_cell("fn").expect("the added line's fn keyword must be rendered");
        let fn_cell = buf.cell((fx, fy)).expect("cell exists");
        assert_eq!(
            fn_cell.fg, theme.keyword,
            "keyword colour on the selected row"
        );
        assert_eq!(
            fn_cell.bg, theme.line,
            "selection background beats the tint"
        );
        assert!(fn_cell.modifier.contains(Modifier::BOLD));
        for x in 0..area.width {
            let cell = buf.cell((x, fy)).expect("cell exists");
            assert_ne!(cell.bg, theme.diff_added_bg, "selected row is never tinted");
            assert_ne!(
                cell.bg, theme.diff_removed_bg,
                "selected row is never tinted"
            );
        }

        let (lx, ly) = find_cell("let").expect("the unselected context line's let keyword");
        assert_ne!((lx, ly), (fx, fy));
        let let_cell = buf.cell((lx, ly)).expect("cell exists");
        assert_eq!(
            let_cell.fg, theme.keyword,
            "an unselected row keeps its syntax colour too"
        );
    }

    #[test]
    fn highlight_git_review_viewport_starting_inside_header_lines_still_renders() {
        let mut view = ReviewView::new(None, "o/r".to_string(), 1);
        view.rows = vec![DiffRow {
            kind: RowKind::Context,
            prefix: "    1 1 ".to_string(),
            text: "only-row".to_string(),
            code: None,
        }];
        view.targets = vec![TargetRef {
            row: 0,
            hunk_index: 0,
            target: HunkTarget {
                path: "f".to_string(),
                line: 1,
                side: Side::Right,
            },
        }];
        view.selected_target = 0;

        // Header is 4 lines (repo#, shown head, drafts, blank): no hunks/status set, so
        // neither optional line is pushed. With height 4 the margin-based scroll lands
        // inside that header range rather than at its start or past it.
        let theme = Theme::default();
        let overview = Overview::default();
        let cx = render_cx(&theme, &overview);
        let area = Rect::new(0, 0, 40, 4);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        let screen: Vec<String> = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .filter_map(|x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
                    .collect()
            })
            .collect();
        let joined = screen.join("\n");
        assert!(
            !joined.contains("o/r #1"),
            "earlier header lines must have scrolled out:\n{joined}"
        );
        assert!(
            joined.contains("only-row"),
            "the single row must still be visible:\n{joined}"
        );
    }

    #[test]
    fn highlight_git_review_diff_over_65535_rows_still_shows_selected_row() {
        let total = 65_537usize;
        let mut view = ReviewView::new(None, "o/r".to_string(), 1);
        view.rows = (0..total)
            .map(|i| DiffRow {
                kind: RowKind::Context,
                prefix: format!("    {i:>5} {i:>5} "),
                text: format!("line-{i}"),
                code: None,
            })
            .collect();
        let target_row = total - 1;
        view.targets = vec![TargetRef {
            row: target_row,
            hunk_index: 0,
            target: HunkTarget {
                path: "f".to_string(),
                line: 1,
                side: Side::Right,
            },
        }];
        view.selected_target = 0;

        let theme = Theme::default();
        let overview = Overview::default();
        let cx = RenderCx {
            theme: &theme,
            focused: true,
            overview: &overview,
            now: 0,
        };
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf, &cx);

        let needle = format!("line-{target_row}");
        let shown = (0..area.height).any(|row| {
            let text: String = (0..area.width)
                .filter_map(|x| buf.cell((x, area.y + row)).map(|c| c.symbol().to_string()))
                .collect();
            text.contains(&needle)
        });
        assert!(shown, "selected row {needle} must still be shown");
    }
}
