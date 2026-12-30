use std::path::PathBuf;

use gakode_contracts::{ClientRequest, ClientResponse, ClientResult, OpenMode};
use gakode_core::{InputEvent, KeyCode};
use gakode_tui::{Action, Capture, Cx, Handled, Place, RenderCx, Then, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Widget},
};
use serde_json::Value;

pub struct DiscoverView {
    paths: Vec<PathBuf>,
    selected: usize,
    pending: bool,
}

pub fn create(_arg: &Value) -> Box<dyn View> {
    Box::new(DiscoverView {
        paths: Vec::new(),
        selected: 0,
        pending: false,
    })
}

impl View for DiscoverView {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "discover".to_string(),
            arg: Value::Null,
        }
    }

    fn title(&self) -> String {
        "Discover projects".into()
    }

    fn capture(&self) -> Capture {
        Capture::Normal
    }

    fn open(&mut self, cx: &mut Cx) {
        cx.request(ClientRequest::ProjectDiscover);
        self.pending = true;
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
            KeyCode::Char('j') | KeyCode::Down => {
                if self.selected + 1 < self.paths.len() {
                    self.selected += 1;
                }
                Handled::Yes
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Handled::Yes
            }
            KeyCode::Enter => {
                if let Some(root) = self.paths.get(self.selected).cloned() {
                    cx.act(Action::CloseWindow);
                    cx.act(Action::Request {
                        req: ClientRequest::ProjectOpen {
                            root,
                            mode: OpenMode::Default,
                        },
                        then: Then::Open {
                            place: Place::Current,
                        },
                    });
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

    fn response(&mut self, _tag: u64, result: &ClientResult, _cx: &mut Cx) {
        if !self.pending {
            return;
        }
        self.pending = false;
        if let ClientResult::Ok {
            value: ClientResponse::Paths { paths },
        } = result
        {
            self.paths = paths.clone();
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCx) -> Option<(u16, u16)> {
        let theme = cx.theme;
        let mut lines = Vec::new();
        if self.pending {
            lines.push(Line::styled(
                "looking for new projects...",
                Style::default().fg(theme.muted),
            ));
        } else if self.paths.is_empty() {
            lines.push(Line::styled(
                "no new projects found",
                Style::default().fg(theme.muted),
            ));
        } else {
            for (i, path) in self.paths.iter().enumerate() {
                let style = if i == self.selected {
                    Style::default()
                        .fg(theme.white)
                        .bg(theme.line)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(Line::styled(path.display().to_string(), style));
            }
        }
        Paragraph::new(lines).render(area, buf);
        None
    }
}
