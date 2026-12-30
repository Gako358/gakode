use gakode_contracts::{ClientRequest, ClientResult, NoticeLevel, Push};
use gakode_core::InputEvent;
use gakode_tui::{Action, Capture, Cx, Handled, Harness, View, ViewSpec};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

/// A view whose own `command()`/`message()` the three M1 round-1 crates could not drive
/// through the Harness; this exercises the fix directly.
struct CommandFixture {
    last_command: Option<String>,
    last_message: Option<Value>,
}

impl View for CommandFixture {
    fn spec(&self) -> ViewSpec {
        ViewSpec {
            kind: "command-fixture".to_string(),
            arg: Value::Null,
        }
    }
    fn title(&self) -> String {
        "command-fixture".to_string()
    }
    fn capture(&self) -> Capture {
        Capture::Normal
    }
    fn open(&mut self, _cx: &mut Cx) {}
    fn close(&mut self, _cx: &mut Cx) {}
    fn input(&mut self, _ev: &InputEvent, _cx: &mut Cx) -> Handled {
        Handled::No
    }
    fn command(&mut self, id: &str, _cx: &mut Cx) -> Handled {
        if id == "known.command" {
            self.last_command = Some(id.to_string());
            Handled::Yes
        } else {
            Handled::No
        }
    }
    fn message(&mut self, value: Value, _cx: &mut Cx) {
        self.last_message = Some(value);
    }
    fn push(&mut self, _push: &Push, _cx: &mut Cx) {}
    fn response(&mut self, _tag: u64, _result: &ClientResult, _cx: &mut Cx) {}
    fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        _cx: &gakode_tui::RenderCx,
    ) -> Option<(u16, u16)> {
        let text = format!(
            "cmd={} msg={}",
            self.last_command
                .clone()
                .unwrap_or_else(|| "none".to_string()),
            self.last_message
                .as_ref()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
        buf.set_string(area.x, area.y, text, ratatui::style::Style::default());
        None
    }
}

fn sample_global(cx: &mut Cx) {
    cx.act(Action::Notice {
        level: NoticeLevel::Info,
        text: "global-ran".to_string(),
    });
    cx.request(ClientRequest::Status);
}

#[test]
fn harness_command_reaches_the_views_own_command_method() {
    let mut harness = Harness::new(
        Box::new(CommandFixture {
            last_command: None,
            last_message: None,
        }),
        20,
        5,
    );
    assert_eq!(harness.command("unknown.command"), Handled::No);
    assert_eq!(harness.command("known.command"), Handled::Yes);
    let screen = harness.screen().join("\n");
    assert!(
        screen.contains("cmd=known.command"),
        "screen was:\n{screen}"
    );
}

#[test]
fn harness_message_reaches_the_views_own_message_method() {
    let mut harness = Harness::new(
        Box::new(CommandFixture {
            last_command: None,
            last_message: None,
        }),
        50,
        5,
    );
    harness.message(serde_json::json!({"area": {"cols": 10, "rows": 4}}));
    let screen = harness.screen().join("\n");
    assert!(screen.contains("\"cols\":10"), "screen was:\n{screen}");
}

#[test]
fn harness_global_runs_a_registered_command_function_directly() {
    let mut harness = Harness::new(
        Box::new(CommandFixture {
            last_command: None,
            last_message: None,
        }),
        20,
        5,
    );
    harness.global(sample_global);
    let actions = harness.actions();
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::Notice { text, .. } if text == "global-ran")),
        "global() should run the given CommandFn against a real Cx"
    );
    let requests = harness.requests();
    assert_eq!(
        requests.len(),
        1,
        "the global command's own cx.request() should be captured too"
    );
}
