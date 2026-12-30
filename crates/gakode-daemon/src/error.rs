use std::io;

#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("another daemon is already running")]
    AlreadyRunning,
    #[error(transparent)]
    Io(#[from] io::Error),
}
