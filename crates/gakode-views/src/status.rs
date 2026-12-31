use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, Overview, ProjectSummary};
use gakode_core::{InputEvent, KeyCode, ProjectId, sanitize};
use gakode_tui::{Action, Capture, Cx, Handled, RenderCx, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::Line,
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::rows::{format_project_state, project_state_kind};

pub struct StatusView {
    project: ProjectId,
    daemon: Option<(String, u32, u32, u32)>,
    pending: bool,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let project = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from)
        .unwrap_or_else(|| ProjectId::from(""));
    Box::new(StatusView {
        project,
        daemon: None,
        pending: false,
    })
}

impl StatusView {
    fn summary<'a>(&self, overview: &'a Overview) -> Option<&'a ProjectSummary> {
        overview.projects.iter().find(|p| p.id == self.project)
    }
}

impl View for StatusView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "status".to_string(),
            arg: Value::Null,
        }
    }

    fn title(&self) -> String {
        "Status".into()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        cx.request(ClientRequest::Status);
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
        Handled::No
    }

    fn command(&mut self, _id: &str, _cx: &mut Cx) -> Handled {
        Handled::No
    }

    fn message(&mut self, _value: Value, _cx: &mut Cx) {}

    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

    fn response(&mut self, _tag: u64, result: &ClientResult, _cx: &mut Cx) {
        if !self.pending {
            return;
        }
        self.pending = false;
        if let ClientResult::Ok {
            value:
                ClientResponse::Status {
                    build,
                    running_turns,
                    terminals,
                    clients,
                },
        } = result
        {
            self.daemon = Some((build.clone(), *running_turns, *terminals, *clients));
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let theme = cx.theme;
        let mut lines = Vec::new();
        match self.summary(cx.overview) {
            Some(p) => {
                let kind = project_state_kind(&p.state);
                let color = match kind {
                    crate::rows::StateKind::Waiting => theme.yellow,
                    crate::rows::StateKind::Failed => theme.red,
                    crate::rows::StateKind::Running => theme.cyan,
                    crate::rows::StateKind::Idle => theme.muted,
                };
                lines.push(Line::styled(
                    format!("{} - {}", sanitize(&p.name), format_project_state(&p.state)),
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
                                mcp.name,
                                if mcp.ok { "ok" } else { "FAILED" },
                                sanitize(detail)
                            ),
                            Style::default().fg(color),
                        ));
                    }
                }
                for warning in &p.warnings {
                    lines.push(Line::styled(
                        format!("warning: {}", sanitize(warning)),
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
        match &self.daemon {
            Some((build, turns, terminals, clients)) => {
                lines.push(Line::styled(
                    format!(
                        "daemon {build}: {turns} turns, {terminals} terminals, {clients} clients"
                    ),
                    Style::default().fg(theme.muted),
                ));
            }
            None if self.pending => lines.push(Line::styled(
                "loading daemon status...",
                Style::default().fg(theme.muted),
            )),
            None => {}
        }
        lines.push(Line::styled(
            "q or Esc to close",
            Style::default().fg(theme.muted),
        ));
        Paragraph::new(lines).render(area, buf);
        None
    }
}
