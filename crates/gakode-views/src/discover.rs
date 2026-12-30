use std::path::PathBuf;

use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, OpenMode, ServiceError,
};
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

const NO_ROOTS_MESSAGE: &str = "no project roots set (projects.discover)";

// A path in the message, or control bytes from an untrusted source, must not reach the
// status line's Paragraph unsanitized; \n/\t are also flattened since this is single-line.
fn display_text(s: &str) -> String {
    gakode_core::sanitize(s).replace(['\n', '\t'], " ")
}

fn notice_for_error(error: &ServiceError) -> (NoticeLevel, String) {
    match error {
        ServiceError::Invalid { message } if message == NO_ROOTS_MESSAGE => (
            NoticeLevel::Warn,
            format!("{message}; SPC p r adds a project"),
        ),
        ServiceError::Invalid { message } | ServiceError::Failed { message } => {
            (NoticeLevel::Error, display_text(message))
        }
        other => (NoticeLevel::Error, display_text(&other.to_string())),
    }
}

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

    fn response(&mut self, _tag: u64, result: &ClientResult, cx: &mut Cx) {
        if !self.pending {
            return;
        }
        self.pending = false;
        match result {
            ClientResult::Ok {
                value: ClientResponse::Paths { paths },
            } => {
                if paths.is_empty() {
                    cx.act(Action::CloseWindow);
                    cx.act(Action::Notice {
                        level: NoticeLevel::Info,
                        text: "no new projects found; SPC p r adds a project".into(),
                    });
                } else {
                    self.paths = paths.clone();
                }
            }
            ClientResult::Err { error } => {
                cx.act(Action::CloseWindow);
                let (level, text) = notice_for_error(error);
                cx.act(Action::Notice { level, text });
            }
            _ => {}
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
            let height = usize::from(area.height);
            let start = if height == 0 || self.paths.len() <= height {
                0
            } else {
                self.selected
                    .saturating_sub(height - 1)
                    .min(self.paths.len() - height)
            };
            let end = (start + height).min(self.paths.len());
            for (i, path) in self.paths[start..end].iter().enumerate() {
                let i = start + i;
                let style = if i == self.selected {
                    Style::default()
                        .fg(theme.white)
                        .bg(theme.line)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(Line::styled(
                    display_text(&path.display().to_string()),
                    style,
                ));
            }
        }
        Paragraph::new(lines).render(area, buf);
        None
    }
}
