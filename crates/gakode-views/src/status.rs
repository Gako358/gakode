use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, Overview};
use gakode_core::{InputEvent, KeyCode, Mods, ProjectId};
use gakode_tui::{Action, Capture, Cx, Handled, Place, RenderCx, Theme, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::Line,
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::overview::OverviewView;
use crate::rows::{StateKind, format_project_state, project_state_kind, single_line};

/// `{"project": "<id>"}`: the pre-dashboard shape, kept so stored/recalled window layouts
/// and any external caller still land on that project's diagnostics directly.
fn legacy_project(arg: &Value) -> Option<ProjectId> {
    non_empty_project_id(arg.get("project").and_then(Value::as_str))
}

fn non_empty_project_id(value: Option<&str>) -> Option<ProjectId> {
    value.filter(|s| !s.is_empty()).map(ProjectId::from)
}

pub struct StatusView {
    legacy: Option<ProjectId>,
    origin: Option<ProjectId>,
    dashboard: OverviewView,
    filtered: Option<ProjectId>,
    details: Option<ProjectId>,
    scroll: u16,
    max_scroll: u16,
    status_tag: Option<u64>,
    daemon: Option<(String, u32, u32, u32)>,
    daemon_error: Option<String>,
    pending: bool,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let legacy = legacy_project(arg);
    let origin = non_empty_project_id(arg.get("origin").and_then(Value::as_str));
    Box::new(StatusView {
        legacy,
        origin,
        dashboard: OverviewView::dashboard(),
        filtered: None,
        details: None,
        scroll: 0,
        max_scroll: 0,
        status_tag: None,
        daemon: None,
        daemon_error: None,
        pending: false,
    })
}

impl StatusView {
    fn daemon_line(&self, theme: &Theme) -> Line<'static> {
        match (&self.daemon_error, &self.daemon) {
            (Some(err), _) => Line::styled(
                format!("daemon error: {}", single_line(err)),
                Style::default().fg(theme.red),
            ),
            (None, Some((build, turns, terminals, clients))) => Line::styled(
                format!(
                    "daemon {build} (snapshot): {turns} turns, {terminals} terminals, {clients} clients"
                ),
                Style::default().fg(theme.muted),
            ),
            (None, None) if self.pending => {
                Line::styled("loading daemon status...", Style::default().fg(theme.muted))
            }
            (None, None) => Line::raw(""),
        }
    }

    fn scope_label(&self, overview: &Overview) -> String {
        let Some(id) = &self.filtered else {
            return "All projects".into();
        };
        let name = overview
            .projects
            .iter()
            .find(|p| &p.id == id)
            .map_or(id.as_str(), |p| p.name.as_str());
        single_line(name).into_owned()
    }

    fn details_lines(
        &self,
        project: &ProjectId,
        overview: &Overview,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        match overview.projects.iter().find(|p| &p.id == project) {
            Some(p) => {
                let kind = project_state_kind(&p.state);
                let color = match kind {
                    StateKind::Waiting => theme.yellow,
                    StateKind::Failed => theme.red,
                    StateKind::Running => theme.cyan,
                    StateKind::Idle => theme.muted,
                };
                lines.push(Line::styled(
                    format!(
                        "{} - {}",
                        single_line(&p.name),
                        format_project_state(&p.state)
                    ),
                    Style::default().fg(color),
                ));
                lines.push(Line::raw(if p.jailed { "jailed" } else { "unjailed" }));
                if p.mcp.is_empty() {
                    lines.push(Line::raw("no MCP servers"));
                } else {
                    for mcp in &p.mcp {
                        let color = if mcp.ok { theme.green } else { theme.red };
                        let detail = mcp.message.as_deref().unwrap_or("");
                        lines.push(Line::styled(
                            format!(
                                "mcp {}: {} {}",
                                single_line(&mcp.name),
                                if mcp.ok { "ok" } else { "FAILED" },
                                single_line(detail)
                            ),
                            Style::default().fg(color),
                        ));
                    }
                }
                for warning in &p.warnings {
                    lines.push(Line::styled(
                        format!("warning: {}", single_line(warning)),
                        Style::default().fg(theme.yellow),
                    ));
                }
            }
            None => lines.push(Line::styled(
                "project not found",
                Style::default().fg(theme.red),
            )),
        }
        lines.push(Line::raw(""));
        lines.push(self.daemon_line(theme));
        let help = if self.legacy.is_some() {
            "q or Esc to close"
        } else {
            "i back to list, q or Esc to close"
        };
        lines.push(Line::styled(help, Style::default().fg(theme.muted)));
        lines
    }

    fn render_footer(&self, area: Rect, buf: &mut Buffer, cx: &RenderCx) {
        let theme = cx.theme;
        let lines = vec![
            Line::styled(
                format!("live: {}", self.scope_label(cx.overview)),
                Style::default().fg(theme.fg),
            ),
            self.daemon_line(theme),
            Line::styled(
                "p filter, i diagnostics, RET open, q or Esc to close",
                Style::default().fg(theme.muted),
            ),
        ];
        Paragraph::new(lines).render(area, buf);
    }

    fn toggle_filter(&mut self, cx: &Cx) {
        if self.filtered.is_some() {
            self.filtered = None;
            self.dashboard.set_filter(None);
            return;
        }
        let overview = cx.overview();
        let target = self
            .origin
            .clone()
            .filter(|id| overview.projects.iter().any(|p| &p.id == id))
            .or_else(|| self.dashboard.selected_project(overview));
        if let Some(id) = target {
            self.filtered = Some(id.clone());
            self.dashboard.set_filter(Some(id));
        }
    }

    fn enter_details(&mut self, cx: &mut Cx) {
        let target = self
            .dashboard
            .selected_project(cx.overview())
            .or_else(|| self.origin.clone());
        match target {
            Some(id) => {
                self.details = Some(id);
                self.scroll = 0;
            }
            None => cx.act(Action::Notice {
                level: gakode_contracts::NoticeLevel::Info,
                text: "No project to show diagnostics for".into(),
            }),
        }
    }

    fn activate(&mut self, cx: &mut Cx) {
        let target = self.dashboard.target(cx.overview());
        match target {
            Some(spec) => {
                cx.act(Action::CloseWindow);
                cx.act(Action::Open {
                    spec,
                    place: Place::Split,
                });
            }
            None => cx.act(Action::Notice {
                level: gakode_contracts::NoticeLevel::Warn,
                text: "Selection is no longer available".into(),
            }),
        }
    }
}

impl View for StatusView {
    fn spec(&self) -> ViewSpec {
        let arg = match &self.legacy {
            Some(id) => serde_json::json!({ "project": id.as_str() }),
            None => serde_json::json!({
                "scope": "all",
                "origin": self.origin.as_ref().map(ProjectId::as_str),
            }),
        };
        ViewSpec {
            kind: "status".to_string(),
            arg,
        }
    }

    fn title(&self) -> String {
        "Status".into()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        self.status_tag = Some(cx.request(ClientRequest::Status));
        self.pending = true;
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
            cx.act(Action::CloseWindow);
            return Handled::Yes;
        }
        if key.mods != Mods::default() {
            return Handled::No;
        }
        if self.legacy.is_some() || self.details.is_some() {
            return match key.code {
                KeyCode::Char('j') => {
                    self.scroll = self.scroll.saturating_add(1).min(self.max_scroll);
                    Handled::Yes
                }
                KeyCode::Char('k') => {
                    self.scroll = self.scroll.saturating_sub(1);
                    Handled::Yes
                }
                KeyCode::Char('i') if self.legacy.is_none() => {
                    self.details = None;
                    self.scroll = 0;
                    Handled::Yes
                }
                _ => Handled::No,
            };
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Char('k') => self.dashboard.input(ev, cx),
            KeyCode::Char('p') => {
                self.toggle_filter(cx);
                Handled::Yes
            }
            KeyCode::Char('i') => {
                self.enter_details(cx);
                Handled::Yes
            }
            KeyCode::Enter => {
                self.activate(cx);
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

    fn response(&mut self, tag: u64, result: &ClientResult, _cx: &mut Cx) {
        if self.status_tag != Some(tag) {
            return;
        }
        self.pending = false;
        match result {
            ClientResult::Ok {
                value:
                    ClientResponse::Status {
                        build,
                        running_turns,
                        terminals,
                        clients,
                    },
            } => {
                self.daemon = Some((build.clone(), *running_turns, *terminals, *clients));
            }
            ClientResult::Err { error } => {
                self.daemon_error = Some(error.to_string());
            }
            _ => {}
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        match self.legacy.as_ref().or(self.details.as_ref()) {
            Some(project) => {
                let lines = self.details_lines(project, cx.overview, cx.theme);
                let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
                self.max_scroll = total.saturating_sub(area.height);
                self.scroll = self.scroll.min(self.max_scroll);
                Paragraph::new(lines)
                    .scroll((self.scroll, 0))
                    .render(area, buf);
            }
            None => {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(1), Constraint::Length(3)])
                    .split(area);
                self.dashboard.render(chunks[0], buf, cx);
                self.render_footer(chunks[1], buf, cx);
            }
        }
        None
    }
}
