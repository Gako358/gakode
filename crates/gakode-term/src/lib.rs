//! PTYs, terminal state on `alacritty_terminal`, changed rows by revision,
//! key, mouse and paste encoding. See IF-14 of the plan.

pub mod keys;
pub mod mouse;
pub mod paste;

mod emulator;
mod pty;
mod service;

pub use service::TermService;
