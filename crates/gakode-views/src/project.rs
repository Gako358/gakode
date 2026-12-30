use gakode_contracts::{
    ClientRequest, ClientResult, OpenMode, Overview, ProjectState, ProjectSummary, Push,
};
use gakode_core::{InputEvent, KeyCode, ProjectId, sanitize};
use gakode_tui::{Capture, Cx, Handled, RenderCx, Theme, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::actions::confirm_unjailed;
use crate::rows::{
    StateKind, chat_state_kind, format_cost, format_project_state, format_state, format_tokens,
    project_state_kind,
};

pub struct ProjectView {
    id: ProjectId,
    title: String,
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let id = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from)
        .unwrap_or_else(|| ProjectId::from(""));
    let title = id.as_str().to_string();
    Box::new(ProjectView { id, title })
}

fn state_color(theme: &Theme, kind: StateKind) -> ratatui::style::Color {
    match kind {
        StateKind::Waiting => theme.yellow,
        StateKind::Failed => theme.red,
        StateKind::Running => theme.cyan,
        StateKind::Idle => theme.muted,
    }
}

impl ProjectView {
    fn summary<'a>(&self, overview: &'a Overview) -> Option<&'a ProjectSummary> {
        overview.projects.iter().find(|p| p.id == self.id)
    }

    fn refresh_title(&mut self, overview: &Overview) {
        if let Some(p) = self.summary(overview) {
            self.title = sanitize(&p.name).into_owned();
        }
    }
}

impl View for ProjectView {
    fn spec(&self) -> ViewSpec {
        ViewSpec::project(&self.id)
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        self.refresh_title(cx.overview());
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        if key.mods.ctrl || key.mods.alt || key.mods.logo {
            return Handled::No;
        }
        match &key.code {
            KeyCode::Char('r') => {
                let target = self
                    .summary(cx.overview())
                    .filter(|p| {
                        matches!(p.state, ProjectState::Failed { .. } | ProjectState::Closed)
                    })
                    .map(|p| p.root.clone());
                if let Some(root) = target {
                    cx.request(ClientRequest::ProjectOpen {
                        root,
                        mode: OpenMode::Default,
                    });
                }
                Handled::Yes
            }
            KeyCode::Char('U') => {
                let target = self
                    .summary(cx.overview())
                    .map(|p| (p.name.clone(), p.root.clone()));
                if let Some((name, root)) = target {
                    cx.act(confirm_unjailed(&name, root));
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

    fn push(&mut self, push: &Push, _cx: &mut Cx) {
        if let Push::Overview { overview } = push {
            self.refresh_title(overview);
        }
    }

    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let overview = cx.overview;
        let theme = cx.theme;
        let Some(summary) = self.summary(overview) else {
            Paragraph::new(Line::styled(
                "project not found",
                Style::default().fg(theme.red),
            ))
            .render(area, buf);
            return None;
        };
        let kind = project_state_kind(&summary.state);
        let mut state_text = format_project_state(&summary.state);
        if let ProjectState::Starting { since, .. } = &summary.state {
            let elapsed = cx.now.saturating_sub(*since) / 1000;
            state_text = format!("{state_text} ({elapsed}s elapsed)");
        }
        let mut lines = vec![
            Line::from(vec![
                Span::styled(
                    sanitize(&summary.name).into_owned(),
                    Style::default().fg(theme.blue).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(" ({})", summary.root.display())),
            ]),
            Line::from(vec![
                Span::styled(state_text, Style::default().fg(state_color(theme, kind))),
                Span::raw(format!(
                    "  {}",
                    if summary.jailed { "jailed" } else { "unjailed" }
                )),
            ]),
        ];
        match &summary.state {
            ProjectState::Failed { failure } => {
                lines.push(Line::styled(
                    failure.message.clone(),
                    Style::default().fg(theme.red),
                ));
                if failure.can_open_unjailed {
                    lines.push(Line::raw("press U to open unjailed"));
                }
                lines.push(Line::raw("press r to retry"));
            }
            ProjectState::Closed => {
                lines.push(Line::raw("press r to open, U to open unjailed"));
            }
            ProjectState::Ready => {
                lines.push(Line::styled(
                    "SPC e e: open last or new chat, then i to write",
                    Style::default().fg(theme.muted),
                ));
            }
            ProjectState::Starting { .. } => {}
        }
        for warning in &summary.warnings {
            lines.push(Line::styled(
                format!("warning: {}", sanitize(warning)),
                Style::default().fg(theme.yellow),
            ));
        }
        if !summary.mcp.is_empty() {
            lines.push(Line::styled(
                "mcp servers:",
                Style::default().fg(theme.muted),
            ));
            for mcp in &summary.mcp {
                let color = if mcp.ok { theme.green } else { theme.red };
                let text = match (&mcp.message, mcp.ok) {
                    (Some(m), _) => format!(
                        "  {} {}: {}",
                        if mcp.ok { "ok" } else { "FAILED" },
                        mcp.name,
                        sanitize(m)
                    ),
                    (None, true) => format!("  ok {}", mcp.name),
                    (None, false) => format!("  FAILED {}", mcp.name),
                };
                lines.push(Line::styled(text, Style::default().fg(color)));
            }
        }
        for chat in overview.chats.iter().filter(|c| c.project == self.id) {
            let indent = if chat.parent.is_some() { "    " } else { "  " };
            lines.push(Line::from(vec![
                Span::raw(indent),
                Span::raw(sanitize(&chat.title).into_owned()),
                Span::raw(" "),
                Span::styled(
                    format_state(&chat.state),
                    Style::default().fg(state_color(theme, chat_state_kind(&chat.state))),
                ),
                Span::raw(format!(
                    " {}/{} {} {}",
                    chat.tasks_done,
                    chat.tasks_total,
                    format_tokens(&chat.usage, chat.context_percent),
                    format_cost(chat.cost_usd, chat.cost_estimated)
                )),
            ]));
        }
        for term in overview
            .terminals
            .iter()
            .filter(|t| t.project.as_ref() == Some(&self.id))
        {
            let text = match term.exited {
                Some(code) => format!("  terminal {} (exited {code})", sanitize(&term.title)),
                None => format!("  terminal {}", sanitize(&term.title)),
            };
            let color = if term.exited.is_some() {
                theme.muted
            } else {
                theme.fg
            };
            lines.push(Line::styled(text, Style::default().fg(color)));
        }
        Paragraph::new(lines).render(area, buf);
        None
    }
}
