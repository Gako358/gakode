mod chat;
mod prompt;
mod recovery;
mod service;
mod slash;
mod time;
mod turn;

pub use service::{ChatDeps, ChatService};

pub(crate) fn io_err(e: std::io::Error) -> gakode_contracts::ServiceError {
    gakode_contracts::ServiceError::Failed {
        message: e.to_string(),
    }
}
