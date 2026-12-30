use std::path::PathBuf;

use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, TermKind, TermOpen};
use gakode_core::{InputEvent, KeyCode, ProjectId};
use gakode_tui::{Action, Capture, Cx, Handled, Place, RenderCx, Then, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

use crate::commands::project_root;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FindMode {
    Files,
    Text,
}

pub struct FindView {
    project: ProjectId,
    mode: FindMode,
    place: Place,
    query: String,
    lines: Vec<String>,
    filtered: Vec<usize>,
    selected: usize,
    pending_tag: Option<u64>,
}

fn place_from_arg(arg: &Value) -> Place {
    match arg.get("place").and_then(Value::as_str) {
        Some("split") => Place::Split,
        Some("vsplit") => Place::VSplit,
        Some("float") => Place::Float,
        _ => Place::Current,
    }
}

pub fn create(arg: &Value) -> Box<dyn View> {
    let project = arg
        .get("project")
        .and_then(Value::as_str)
        .map(ProjectId::from)
        .unwrap_or_else(|| ProjectId::from(""));
    let mode = match arg.get("mode").and_then(Value::as_str) {
        Some("text") => FindMode::Text,
        _ => FindMode::Files,
    };
    let place = place_from_arg(arg);
    Box::new(FindView {
        project,
        mode,
        place,
        query: String::new(),
        lines: Vec::new(),
        filtered: Vec::new(),
        selected: 0,
        pending_tag: None,
    })
}

impl FindView {
    fn fetch_files(&mut self, cx: &mut Cx) {
        self.pending_tag = Some(cx.request(ClientRequest::ProjectExec {
            project: self.project.clone(),
            argv: vec!["rg".into(), "--files".into()],
            stdin: None,
        }));
    }

    fn fetch_text(&mut self, cx: &mut Cx) {
        if self.query.is_empty() {
            self.lines.clear();
            self.filtered.clear();
            self.pending_tag = None;
            return;
        }
        let argv = vec![
            "rg".to_string(),
            "--line-number".to_string(),
            "--column".to_string(),
            "--no-heading".to_string(),
            "--color".to_string(),
            "never".to_string(),
            "-e".to_string(),
            self.query.clone(),
        ];
        self.pending_tag = Some(cx.request(ClientRequest::ProjectExec {
            project: self.project.clone(),
            argv,
            stdin: None,
        }));
    }

    fn refilter_local(&mut self) {
        let needle = self.query.to_lowercase();
        self.filtered = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| needle.is_empty() || l.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
        self.selected = 0;
    }

    fn on_query_changed(&mut self, cx: &mut Cx) {
        match self.mode {
            FindMode::Files => self.refilter_local(),
            FindMode::Text => self.fetch_text(cx),
        }
    }

    fn selected_line(&self) -> Option<&str> {
        self.filtered
            .get(self.selected)
            .and_then(|&i| self.lines.get(i))
            .map(String::as_str)
    }
}

fn parse_grep_line(line: &str) -> Option<(PathBuf, u32)> {
    let mut parts = line.splitn(4, ':');
    let path = parts.next()?;
    let lineno: u32 = parts.next()?.parse().ok()?;
    Some((PathBuf::from(path), lineno))
}

impl View for FindView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "find".to_string(),
            arg: Value::Null,
        }
    }

    fn title(&self) -> String {
        match self.mode {
            FindMode::Files => "Find file".into(),
            FindMode::Text => "Search text".into(),
        }
    }

    fn capture(&self) -> Capture {
        Capture::Text
    }

    fn open(&mut self, cx: &mut Cx) {
        if self.mode == FindMode::Files {
            self.fetch_files(cx);
        }
    }

    fn close(&mut self, _cx: &mut Cx) {}

    fn input(&mut self, ev: &InputEvent, cx: &mut Cx) -> Handled {
        let InputEvent::Key { key } = ev else {
            return Handled::No;
        };
        match &key.code {
            KeyCode::Esc => {
                cx.act(Action::CloseWindow);
                Handled::Yes
            }
            KeyCode::Enter => {
                let Some(root) = project_root(cx.overview(), &self.project) else {
                    cx.act(Action::CloseWindow);
                    return Handled::Yes;
                };
                let Some(line) = self.selected_line() else {
                    cx.act(Action::CloseWindow);
                    return Handled::Yes;
                };
                let (path, lineno) = match self.mode {
                    FindMode::Files => (PathBuf::from(line), None),
                    FindMode::Text => parse_grep_line(line)
                        .map(|(p, n)| (p, Some(n)))
                        .unwrap_or((PathBuf::from(line), None)),
                };
                cx.act(Action::CloseWindow);
                cx.act(Action::Request {
                    req: ClientRequest::TermOpen {
                        open: TermOpen {
                            project: Some(self.project.clone()),
                            cwd: root,
                            kind: TermKind::Editor {
                                path: Some(path),
                                line: lineno,
                            },
                            title: Some("nvim".into()),
                            cols: 80,
                            rows: 24,
                        },
                    },
                    then: Then::Open { place: self.place },
                });
                Handled::Yes
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.on_query_changed(cx);
                Handled::Yes
            }
            KeyCode::Char(c) if !key.mods.ctrl && !key.mods.alt => {
                self.query.push(*c);
                self.on_query_changed(cx);
                Handled::Yes
            }
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Handled::Yes
            }
            KeyCode::Down => {
                if self.selected + 1 < self.filtered.len() {
                    self.selected += 1;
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

    fn push(&mut self, _push: &gakode_contracts::Push, _cx: &mut Cx) {}

    fn response(&mut self, tag: u64, result: &ClientResult, _cx: &mut Cx) {
        if self.pending_tag != Some(tag) {
            return;
        }
        self.pending_tag = None;
        self.lines.clear();
        if let ClientResult::Ok {
            value: ClientResponse::Exec { output },
        } = result
        {
            self.lines = output
                .stdout
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
        }
        match self.mode {
            FindMode::Files => self.refilter_local(),
            FindMode::Text => {
                self.filtered = (0..self.lines.len()).collect();
                self.selected = 0;
            }
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let theme = cx.theme;
        let mut lines = vec![Line::styled(
            format!("> {}", self.query),
            Style::default().fg(theme.white),
        )];
        if self.filtered.is_empty() {
            let text = if self.pending_tag.is_some() {
                "loading..."
            } else {
                "no matches"
            };
            lines.push(Line::styled(text, Style::default().fg(theme.muted)));
        } else {
            for (i, &idx) in self.filtered.iter().enumerate() {
                let style = if i == self.selected {
                    Style::default()
                        .fg(theme.white)
                        .bg(theme.line)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(Line::styled(self.lines[idx].clone(), style));
            }
        }
        Paragraph::new(lines).render(area, buf);
        Some((area.x + 2 + self.query.chars().count() as u16, area.y))
    }
}
