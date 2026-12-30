use std::collections::BTreeMap;

use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, ExecOutput, NoticeLevel};
use gakode_core::{InputEvent, KeyCode, ProjectId, sanitize};
use gakode_tui::{Action, Capture, Cx, Handled, Place, RenderCx, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::gh::{
    gh_project, parse_envelope_data, parse_job_id, parse_log_text, parse_repo_from_remote_url,
};

#[derive(Clone, Debug, Default)]
struct PrSummary {
    title: String,
    body: String,
    state: String,
    author: String,
    head: String,
    url: String,
}

#[derive(Clone, Debug, Default)]
struct CheckItem {
    name: String,
    bucket: String,
    state: String,
    workflow: String,
    link: Option<String>,
}

pub struct PrView {
    preferred_project: Option<ProjectId>,
    request_project: Option<ProjectId>,
    repo: Option<String>,
    number: u64,
    pending: BTreeMap<u64, Pending>,
    summary: Option<PrSummary>,
    checks: Vec<CheckItem>,
    selected_check: usize,
    scroll_top: usize,
    follow_selection: bool,
    focus_log: bool,
    threads: Vec<String>,
    log_text: Option<String>,
    notice: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pending {
    ResolveRepo,
    View,
    Checks,
    Threads,
    JobLog,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let preferred_project = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from);
    let repo = arg.get("repo").and_then(Value::as_str).map(str::to_string);
    let number = arg
        .get("number")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    Box::new(PrView {
        preferred_project,
        request_project: None,
        repo,
        number,
        pending: BTreeMap::new(),
        summary: None,
        checks: Vec::new(),
        selected_check: 0,
        scroll_top: 0,
        follow_selection: true,
        focus_log: false,
        threads: Vec::new(),
        log_text: None,
        notice: None,
    })
}

impl PrView {
    fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some(text.into());
    }

    fn gh_request_project(&mut self, cx: &Cx) -> Option<ProjectId> {
        if let Some(project) = &self.request_project {
            return Some(project.clone());
        }
        let picked = gh_project(cx.overview(), self.preferred_project.as_ref());
        self.request_project = picked.clone();
        picked
    }

    fn resolve_repo(&mut self, cx: &mut Cx) {
        let Some(project) = self.preferred_project.clone() else {
            self.set_notice("Missing repository; open by URL or select a project");
            return;
        };
        let tag = cx.request(ClientRequest::ProjectExec {
            project,
            argv: vec![
                "git".into(),
                "remote".into(),
                "get-url".into(),
                "origin".into(),
            ],
            stdin: None,
        });
        self.pending.insert(tag, Pending::ResolveRepo);
    }

    fn request_gh(&mut self, cx: &mut Cx, tool: &str, args: Value, pending: Pending) {
        let Some(project) = self.gh_request_project(cx) else {
            self.set_notice("No ready project with gh MCP server");
            return;
        };
        let tag = cx.request(ClientRequest::ProjectTool {
            project,
            tool: tool.to_string(),
            args,
        });
        self.pending.insert(tag, pending);
    }

    fn refresh(&mut self, cx: &mut Cx) {
        self.focus_log = false;
        self.follow_selection = true;
        let Some(repo) = self.repo.clone() else {
            self.resolve_repo(cx);
            return;
        };
        let number = self.number;
        self.request_gh(
            cx,
            "gh__pr_view",
            serde_json::json!({"repo": repo, "number": number}),
            Pending::View,
        );
        self.request_gh(
            cx,
            "gh__pr_checks",
            serde_json::json!({"repo": repo, "number": number}),
            Pending::Checks,
        );
        self.request_gh(
            cx,
            "gh__pr_threads",
            serde_json::json!({"repo": repo, "number": number}),
            Pending::Threads,
        );
    }

    fn open_review(&self, cx: &mut Cx) {
        let Some(project) = self
            .request_project
            .clone()
            .or(self.preferred_project.clone())
        else {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "No project selected for review".into(),
            });
            return;
        };
        let Some(repo) = &self.repo else {
            cx.act(Action::Notice {
                level: NoticeLevel::Warn,
                text: "Repository is unresolved".into(),
            });
            return;
        };
        cx.act(Action::Open {
            spec: ViewSpec {
                kind: "pr-review".to_string(),
                arg: serde_json::json!({
                    "project": project.as_str(),
                    "repo": repo,
                    "number": self.number,
                }),
            },
            place: Place::Current,
        });
    }

    fn maybe_open_log(&mut self, cx: &mut Cx) {
        let Some(check) = self.checks.get(self.selected_check) else {
            return;
        };
        if check.bucket != "fail" {
            return;
        }
        let Some(link) = check.link.as_deref() else {
            self.set_notice("Failed check has no log link");
            return;
        };
        let Some(job) = parse_job_id(link) else {
            self.set_notice("Failed check link does not include a job id");
            return;
        };
        let Some(repo) = self.repo.as_deref() else {
            self.set_notice("Repository is unresolved");
            return;
        };
        self.request_gh(
            cx,
            "gh__job_log",
            serde_json::json!({"repo": repo, "job": job, "failedOnly": true}),
            Pending::JobLog,
        );
    }

    fn parse_summary(data: &Value) -> PrSummary {
        PrSummary {
            title: data
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            body: data
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            state: data
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN")
                .to_string(),
            author: data
                .get("author")
                .and_then(|v| v.get("login"))
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
            head: data
                .get("headRefOid")
                .and_then(Value::as_str)
                .or_else(|| {
                    data.get("head")
                        .and_then(|v| v.get("oid"))
                        .and_then(Value::as_str)
                })
                .or_else(|| {
                    data.get("head")
                        .and_then(|v| v.get("sha"))
                        .and_then(Value::as_str)
                })
                .unwrap_or_default()
                .to_string(),
            url: data
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }
    }

    fn parse_checks(data: &Value) -> Result<Vec<CheckItem>, String> {
        let checks = data
            .as_array()
            .ok_or_else(|| "checks payload is not an array".to_string())?;
        let mut out = Vec::with_capacity(checks.len());
        for check in checks {
            out.push(CheckItem {
                name: check
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("unnamed")
                    .to_string(),
                bucket: check
                    .get("bucket")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                state: check
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("UNKNOWN")
                    .to_string(),
                workflow: check
                    .get("workflow")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                link: check
                    .get("link")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
        Ok(out)
    }

    fn parse_threads(data: &Value) -> Vec<String> {
        let root = data
            .get("data")
            .and_then(|v| v.get("repository"))
            .and_then(|v| v.get("pullRequest"));
        let Some(pr) = root else {
            return vec!["No thread data".into()];
        };
        let mut lines = Vec::new();
        let reviews = pr
            .get("reviews")
            .and_then(|v| v.get("nodes"))
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let comments = pr
            .get("comments")
            .and_then(|v| v.get("nodes"))
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        lines.push(format!(
            "reviews: {reviews}, top-level comments: {comments}"
        ));
        if let Some(threads) = pr
            .get("reviewThreads")
            .and_then(|v| v.get("nodes"))
            .and_then(Value::as_array)
        {
            for thread in threads {
                let path = thread.get("path").and_then(Value::as_str).unwrap_or("?");
                let line = thread
                    .get("line")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                let resolved = thread
                    .get("isResolved")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let state = if resolved { "resolved" } else { "open" };
                lines.push(format!("{path}:{line} [{state}]"));

                let thread_comments = thread
                    .get("comments")
                    .and_then(|v| v.get("nodes"))
                    .and_then(Value::as_array);
                if let Some(thread_comments) = thread_comments {
                    if thread_comments.is_empty() {
                        lines.push("  (no comments)".to_string());
                    }
                    for comment in thread_comments {
                        let author = comment
                            .get("author")
                            .and_then(|v| v.get("login"))
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let body = comment
                            .get("body")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let mut body_lines = body.lines();
                        if let Some(first_line) = body_lines.next() {
                            lines.push(format!("  {author}: {}", sanitize(first_line)));
                            for body_line in body_lines {
                                lines.push(format!("    {}", sanitize(body_line)));
                            }
                        } else {
                            lines.push(format!("  {author}:"));
                        }
                    }
                } else {
                    lines.push("  (no comments)".to_string());
                }
            }
        }
        lines
    }

    fn notice_error(&mut self, cx: &mut Cx, text: String) {
        self.set_notice(text.clone());
        cx.act(Action::Notice {
            level: NoticeLevel::Warn,
            text,
        });
    }

    fn ensure_visible(&mut self, line: usize, total_lines: usize, viewport_height: usize) {
        if viewport_height == 0 {
            self.scroll_top = 0;
            return;
        }
        let max_top = total_lines.saturating_sub(viewport_height);
        self.scroll_top = self.scroll_top.min(max_top);
        if line < self.scroll_top {
            self.scroll_top = line;
        } else {
            let bottom = self
                .scroll_top
                .saturating_add(viewport_height.saturating_sub(1));
            if line > bottom {
                self.scroll_top = line.saturating_sub(viewport_height.saturating_sub(1));
            }
        }
        self.scroll_top = self.scroll_top.min(max_top);
    }

    fn scroll_by(&mut self, delta: isize) {
        if delta < 0 {
            self.scroll_top = self.scroll_top.saturating_sub((-delta) as usize);
        } else {
            self.scroll_top = self.scroll_top.saturating_add(delta as usize);
        }
        self.follow_selection = false;
        self.focus_log = false;
    }
}

impl View for PrView {
    fn spec(&self) -> ViewSpec {
        let mut arg = serde_json::json!({"number": self.number});
        if let Some(project) = &self.preferred_project {
            arg["project"] = Value::String(project.as_str().to_string());
        }
        if let Some(repo) = &self.repo {
            arg["repo"] = Value::String(repo.clone());
        }
        ViewSpec {
            kind: "pr".to_string(),
            arg,
        }
    }

    fn title(&self) -> String {
        "Pull request".into()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        self.refresh(cx);
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        match key.code {
            KeyCode::Char('j') => {
                if self.selected_check + 1 < self.checks.len() {
                    self.selected_check += 1;
                }
                self.follow_selection = true;
                self.focus_log = false;
                Handled::Yes
            }
            KeyCode::Char('k') => {
                self.selected_check = self.selected_check.saturating_sub(1);
                self.follow_selection = true;
                self.focus_log = false;
                Handled::Yes
            }
            KeyCode::Char('J') => {
                self.scroll_by(1);
                Handled::Yes
            }
            KeyCode::Char('K') => {
                self.scroll_by(-1);
                Handled::Yes
            }
            KeyCode::Char('g') if !key.mods.ctrl && !key.mods.alt && !key.mods.logo => {
                self.refresh(cx);
                Handled::Yes
            }
            KeyCode::Char('r') if !key.mods.ctrl && !key.mods.alt && !key.mods.logo => {
                self.open_review(cx);
                Handled::Yes
            }
            KeyCode::Enter => {
                self.maybe_open_log(cx);
                Handled::Yes
            }
            KeyCode::Esc => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            _ => Handled::No,
        }
    }

    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }

    fn message(&mut self, _value: Value, _cx: &mut Cx) {}

    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

    fn response(&mut self, tag: u64, result: &ClientResult, cx: &mut Cx) {
        let Some(kind) = self.pending.remove(&tag) else {
            return;
        };
        match kind {
            Pending::ResolveRepo => {
                let parsed = match result {
                    ClientResult::Ok {
                        value:
                            ClientResponse::Exec {
                                output: ExecOutput { stdout, .. },
                            },
                    } => parse_repo_from_remote_url(stdout).ok_or_else(|| {
                        "unable to derive owner/repo from origin remote".to_string()
                    }),
                    ClientResult::Err { error } => Err(error.to_string()),
                    _ => Err("unexpected response to git remote query".into()),
                };
                match parsed {
                    Ok(repo) => {
                        self.repo = Some(repo);
                        self.refresh(cx);
                    }
                    Err(err) => self.notice_error(cx, err),
                }
            }
            Pending::View => {
                let parsed = match result {
                    ClientResult::Ok {
                        value: ClientResponse::Tool { result },
                    } => parse_envelope_data(result).map(|data| Self::parse_summary(&data)),
                    ClientResult::Err { error } => Err(error.to_string()),
                    _ => Err("unexpected response to gh__pr_view".into()),
                };
                match parsed {
                    Ok(summary) => {
                        self.summary = Some(summary);
                        self.notice = None;
                    }
                    Err(err) => self.notice_error(cx, err),
                }
            }
            Pending::Checks => {
                let parsed = match result {
                    ClientResult::Ok {
                        value: ClientResponse::Tool { result },
                    } => parse_envelope_data(result).and_then(|data| Self::parse_checks(&data)),
                    ClientResult::Err { error } => Err(error.to_string()),
                    _ => Err("unexpected response to gh__pr_checks".into()),
                };
                match parsed {
                    Ok(checks) => {
                        self.checks = checks;
                        self.selected_check =
                            self.selected_check.min(self.checks.len().saturating_sub(1));
                        self.follow_selection = true;
                    }
                    Err(err) => self.notice_error(cx, err),
                }
            }
            Pending::Threads => {
                let parsed = match result {
                    ClientResult::Ok {
                        value: ClientResponse::Tool { result },
                    } => parse_envelope_data(result).map(|data| Self::parse_threads(&data)),
                    ClientResult::Err { error } => Err(error.to_string()),
                    _ => Err("unexpected response to gh__pr_threads".into()),
                };
                match parsed {
                    Ok(threads) => self.threads = threads,
                    Err(err) => self.notice_error(cx, err),
                }
            }
            Pending::JobLog => {
                let parsed = match result {
                    ClientResult::Ok {
                        value: ClientResponse::Tool { result },
                    } => parse_log_text(result),
                    ClientResult::Err { error } => Err(error.to_string()),
                    _ => Err("unexpected response to gh__job_log".into()),
                };
                match parsed {
                    Ok(log) => {
                        self.log_text = Some(log);
                        self.focus_log = true;
                        self.follow_selection = false;
                    }
                    Err(err) => self.notice_error(cx, err),
                }
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let mut lines = Vec::new();
        let mut selected_check_line = None;
        let mut log_start_line = None;

        if let Some(repo) = &self.repo {
            lines.push(Line::styled(
                format!("{repo}#{}", self.number),
                Style::default()
                    .fg(cx.theme.white)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            lines.push(Line::styled(
                format!("PR #{}", self.number),
                Style::default()
                    .fg(cx.theme.white)
                    .add_modifier(Modifier::BOLD),
            ));
        }

        if let Some(summary) = &self.summary {
            lines.push(Line::raw(format!(
                "{} · {} · head {}",
                summary.state, summary.author, summary.head
            )));
            if !summary.url.is_empty() {
                lines.push(Line::styled(
                    sanitize(&summary.url).into_owned(),
                    Style::default().fg(cx.theme.blue),
                ));
            }
            lines.push(Line::styled(
                sanitize(&summary.title).into_owned(),
                Style::default()
                    .fg(cx.theme.fg)
                    .add_modifier(Modifier::BOLD),
            ));
            for line in summary.body.lines() {
                lines.push(Line::raw(sanitize(line).into_owned()));
            }
        } else {
            lines.push(Line::styled(
                "loading PR details...",
                Style::default().fg(cx.theme.muted),
            ));
        }

        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "Checks (j/k select, Enter on a failed check opens its job log, J/K scroll)",
            Style::default().fg(cx.theme.white),
        ));
        if self.checks.is_empty() {
            lines.push(Line::styled(
                "no checks",
                Style::default().fg(cx.theme.muted),
            ));
        } else {
            let start = lines.len();
            for (idx, check) in self.checks.iter().enumerate() {
                let style = if idx == self.selected_check {
                    selected_check_line = Some(start + idx);
                    Style::default()
                        .bg(cx.theme.line)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                lines.push(Line::styled(
                    format!(
                        "{} [{}] {} ({})",
                        check.name, check.bucket, check.state, check.workflow
                    ),
                    style,
                ));
            }
        }

        lines.push(Line::raw(""));
        lines.push(Line::styled("Threads", Style::default().fg(cx.theme.white)));
        if self.threads.is_empty() {
            lines.push(Line::styled(
                "loading threads...",
                Style::default().fg(cx.theme.muted),
            ));
        } else {
            for thread in &self.threads {
                lines.push(Line::raw(sanitize(thread).into_owned()));
            }
        }

        if let Some(log) = &self.log_text {
            lines.push(Line::raw(""));
            log_start_line = Some(lines.len());
            lines.push(Line::styled(
                "Failed job log",
                Style::default().fg(cx.theme.white),
            ));
            for line in log.lines() {
                lines.push(Line::styled(
                    sanitize(line).into_owned(),
                    Style::default().fg(cx.theme.coral),
                ));
            }
        }

        if let Some(notice) = &self.notice {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                sanitize(notice).into_owned(),
                Style::default().fg(cx.theme.yellow),
            ));
        }

        let viewport_height = area.height as usize;
        if self.focus_log {
            if let Some(line) = log_start_line {
                let target = if self
                    .log_text
                    .as_deref()
                    .is_some_and(|log| log.lines().next().is_some())
                {
                    line.saturating_add(1)
                } else {
                    line
                };
                self.ensure_visible(target, lines.len(), viewport_height);
            }
            self.focus_log = false;
        } else if self.follow_selection {
            if let Some(line) = selected_check_line {
                self.ensure_visible(line, lines.len(), viewport_height);
            }
        } else if viewport_height > 0 {
            self.scroll_top = self
                .scroll_top
                .min(lines.len().saturating_sub(viewport_height));
        } else {
            self.scroll_top = 0;
        }

        Paragraph::new(lines)
            .scroll((self.scroll_top.min(u16::MAX as usize) as u16, 0))
            .render(area, buf);
        None
    }
}
