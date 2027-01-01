use std::path::Path;

use gakode_contracts::{
    ClientRequest, ClientResponse, ClientResult, NoticeLevel, OpenMode, ServiceError,
};
use gakode_core::{InputEvent, KeyCode};
use gakode_tui::{Action, Capture, Cx, Handled, PickItem, Place, RenderCx, Then, View, ViewSpec};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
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

fn pick_item(path: &Path) -> PickItem {
    let name = path.file_name().unwrap_or(path.as_os_str());
    PickItem {
        label: display_text(&name.to_string_lossy()),
        detail: display_text(&path.display().to_string()),
        actions: vec![Action::Request {
            req: ClientRequest::ProjectOpen {
                root: path.to_path_buf(),
                mode: OpenMode::Default,
            },
            then: Then::Open {
                place: Place::Current,
            },
        }],
    }
}

/// Shown only while discovery runs; the found projects are offered in the shared picker.
pub struct DiscoverView {
    pending: bool,
}

pub fn create(_arg: &Value) -> Box<dyn View> {
    Box::new(DiscoverView { pending: false })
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
                cx.act(Action::CloseWindow);
                if paths.is_empty() {
                    cx.act(Action::Notice {
                        level: NoticeLevel::Info,
                        text: "no new projects found; SPC p r adds a project".into(),
                    });
                } else {
                    cx.act(Action::Pick {
                        title: self.title(),
                        items: paths.iter().map(|path| pick_item(path)).collect(),
                    });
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
        Paragraph::new(Line::styled(
            "looking for new projects...",
            Style::default().fg(cx.theme.muted),
        ))
        .render(area, buf);
        None
    }
}
