mod app;
mod bars;
mod client;
mod completion;
mod floats;
mod screen;
mod theme;
mod view;
mod windows;

#[cfg(any(test, feature = "testing"))]
mod harness;

pub use app::{App, Exit, TuiError, run, run_loop};
pub use bars::{format_duration, format_tokens};
pub use client::{Client, ClientError};
pub use completion::{CompletionItem, CompletionList, is_valid_name};
pub use theme::Theme;
pub use view::{
    Action, Binding, Capture, CommandFn, Cx, Handled, PickItem, Place, Registry, RenderCx, Then,
    View, ViewFactory, ViewSpec,
};

#[cfg(any(test, feature = "testing"))]
pub use harness::Harness;

/// How often the UI draws by itself while a chat in one of its panes is working.
pub const TICK: std::time::Duration = std::time::Duration::from_millis(500);

static REDRAW: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Wakes the running UI loop to draw immediately, without a polling timer; the next
/// iteration of `run_loop`'s `tokio::select!` picks it up alongside its other events.
pub fn request_redraw() {
    REDRAW.notify_one();
}
