use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, NoticeLevel};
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

use crate::commands::pr_spec;
use crate::gh::{gh_project, parse_envelope_data};

#[derive(Clone, Debug)]
struct InboxItem {
    repo: String,
    number: u64,
    title: String,
    additions: Option<u64>,
    deletions: Option<u64>,
    changed_files: Option<u64>,
    ci_state: Option<String>,
    latest_review: Option<String>,
}

pub struct InboxView {
    preferred_project: Option<ProjectId>,
    request_project: Option<ProjectId>,
    request_tag: Option<u64>,
    viewer: Option<String>,
    items: Vec<InboxItem>,
    selected: usize,
    scroll_top: usize,
    error: Option<String>,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let preferred_project = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from);
    Box::new(InboxView {
        preferred_project,
        request_project: None,
        request_tag: None,
        viewer: None,
        items: Vec::new(),
        selected: 0,
        scroll_top: 0,
        error: None,
    })
}

impl InboxView {
    fn fetch(&mut self, cx: &mut Cx) {
        self.scroll_top = 0;
        self.selected = self.selected.min(self.items.len().saturating_sub(1));

        self.error = None;
        let project = gh_project(cx.overview(), self.preferred_project.as_ref());
        let Some(project) = project else {
            self.error = Some("No ready project with gh MCP server".into());
            return;
        };
        let tag = cx.request(ClientRequest::ProjectTool {
            project: project.clone(),
            tool: "gh__pr_inbox".into(),
            args: serde_json::json!({}),
        });
        self.request_project = Some(project);
        self.request_tag = Some(tag);
    }

    fn parse_items(data: &Value) -> Result<(Option<String>, Vec<InboxItem>), String> {
        let viewer = data
            .get("viewer")
            .and_then(Value::as_str)
            .map(str::to_string);
        let pulls = data
            .get("pulls")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing pulls array".to_string())?;
        let mut items = Vec::with_capacity(pulls.len());
        for pr in pulls {
            let number = pr
                .get("number")
                .and_then(Value::as_u64)
                .ok_or_else(|| "inbox item missing number".to_string())?;
            let repo = pr
                .get("repository")
                .and_then(Value::as_str)
                .ok_or_else(|| "inbox item missing repository".to_string())?
                .to_string();
            let title = pr
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let latest_review = pr
                .get("viewerLatestReview")
                .and_then(|v| v.get("state"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let ci_state = pr
                .get("ciState")
                .and_then(Value::as_str)
                .map(str::to_string);
            items.push(InboxItem {
                repo,
                number,
                title,
                additions: pr.get("additions").and_then(Value::as_u64),
                deletions: pr.get("deletions").and_then(Value::as_u64),
                changed_files: pr.get("changedFiles").and_then(Value::as_u64),
                ci_state,
                latest_review,
            });
        }
        Ok((viewer, items))
    }

    fn open_selected(&self, cx: &mut Cx) {
        let Some(item) = self.items.get(self.selected) else {
            return;
        };
        cx.act(Action::Open {
            spec: pr_spec(
                self.request_project.clone(),
                Some(item.repo.clone()),
                item.number,
            ),
            place: Place::Current,
        });
    }

    fn ensure_visible(
        &mut self,
        selected_start: usize,
        selected_end: usize,
        total_lines: usize,
        viewport_height: usize,
    ) {
        if viewport_height == 0 {
            self.scroll_top = 0;
            return;
        }
        let max_top = total_lines.saturating_sub(viewport_height);
        self.scroll_top = self.scroll_top.min(max_top);

        let selected_height = selected_end
            .saturating_sub(selected_start)
            .saturating_add(1);
        if selected_height >= viewport_height {
            self.scroll_top = selected_start;
        } else {
            if selected_start < self.scroll_top {
                self.scroll_top = selected_start;
            }
            let bottom = self
                .scroll_top
                .saturating_add(viewport_height.saturating_sub(1));
            if selected_end > bottom {
                self.scroll_top = selected_end.saturating_sub(viewport_height.saturating_sub(1));
            }
        }

        self.scroll_top = self.scroll_top.min(max_top);
    }
}

impl View for InboxView {
    fn spec(&self) -> ViewSpec {
        let arg = self
            .preferred_project
            .as_ref()
            .map(|p| serde_json::json!({"project": p.as_str()}))
            .unwrap_or(Value::Null);
        ViewSpec {
            kind: "pr-inbox".to_string(),
            arg,
        }
    }

    fn title(&self) -> String {
        "PR inbox".into()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        self.fetch(cx);
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        match key.code {
            KeyCode::Char('j') => {
                if self.selected + 1 < self.items.len() {
                    self.selected += 1;
                }
                Handled::Yes
            }
            KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                Handled::Yes
            }
            KeyCode::Char('g') if !key.mods.ctrl && !key.mods.alt && !key.mods.logo => {
                self.fetch(cx);
                Handled::Yes
            }
            KeyCode::Enter => {
                self.open_selected(cx);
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
        if self.request_tag != Some(tag) {
            return;
        }
        self.request_tag = None;
        let parsed = match result {
            ClientResult::Ok {
                value: ClientResponse::Tool { result },
            } => {
                let data = parse_envelope_data(result);
                data.and_then(|data| Self::parse_items(&data))
            }
            ClientResult::Err { error } => Err(error.to_string()),
            _ => Err("unexpected response to gh__pr_inbox".into()),
        };
        match parsed {
            Ok((viewer, items)) => {
                self.viewer = viewer;
                self.items = items;
                self.selected = self.selected.min(self.items.len().saturating_sub(1));
                self.error = None;
            }
            Err(err) => {
                self.items.clear();
                self.error = Some(err.clone());
                cx.act(Action::Notice {
                    level: NoticeLevel::Warn,
                    text: err,
                });
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let mut lines = Vec::new();
        let viewer = self.viewer.as_deref().unwrap_or("?");
        lines.push(Line::styled(
            format!("Review requests for {viewer}"),
            Style::default().fg(cx.theme.white),
        ));
        lines.push(Line::raw(""));
        let mut selected_lines = None;
        if let Some(err) = &self.error {
            lines.push(Line::styled(
                sanitize(err).into_owned(),
                Style::default().fg(cx.theme.red),
            ));
        } else if self.items.is_empty() {
            lines.push(Line::styled(
                "No pull requests request your review",
                Style::default().fg(cx.theme.muted),
            ));
        } else {
            let start = lines.len();
            for (idx, item) in self.items.iter().enumerate() {
                let style = if idx == self.selected {
                    let selected_start = start + idx * 2;
                    selected_lines = Some((selected_start, selected_start + 1));
                    Style::default()
                        .fg(cx.theme.white)
                        .bg(cx.theme.line)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(cx.theme.fg)
                };
                let review = item
                    .latest_review
                    .as_deref()
                    .unwrap_or("none")
                    .to_lowercase();
                let ci = item.ci_state.as_deref().unwrap_or("unknown").to_lowercase();
                let size = format!(
                    "+{} -{} · {} files",
                    item.additions.unwrap_or(0),
                    item.deletions.unwrap_or(0),
                    item.changed_files.unwrap_or(0)
                );
                lines.push(Line::styled(
                    format!("{}#{} {}", item.repo, item.number, sanitize(&item.title)),
                    style,
                ));
                lines.push(Line::styled(
                    format!("    {size} · ci {ci} · my review {review}"),
                    Style::default().fg(cx.theme.muted),
                ));
            }
        }

        if let Some((selected_start, selected_end)) = selected_lines {
            self.ensure_visible(
                selected_start,
                selected_end,
                lines.len(),
                area.height as usize,
            );
        } else {
            self.scroll_top = 0;
        }

        Paragraph::new(lines)
            .scroll((self.scroll_top.min(u16::MAX as usize) as u16, 0))
            .render(area, buf);
        None
    }
}
