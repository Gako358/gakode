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
pub use client::{Client, ClientError};
pub use completion::{CompletionItem, CompletionList, is_valid_name};
pub use theme::Theme;
pub use view::{
    Action, Binding, Capture, CommandFn, Cx, Handled, PickItem, Place, Registry, RenderCx, Then,
    View, ViewFactory, ViewSpec,
};

#[cfg(any(test, feature = "testing"))]
pub use harness::Harness;

static REDRAW: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Wakes the running UI loop to draw immediately, without a polling timer; the next
/// iteration of `run_loop`'s `tokio::select!` picks it up alongside its other events.
pub fn request_redraw() {
    REDRAW.notify_one();
}
