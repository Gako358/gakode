mod dispatch;
mod error;
mod focus;
mod notify;
mod overview;
mod server;
mod session;
mod shared;
mod term_size;

pub use error::DaemonError;
pub use notify::{Notification, NotificationKind, Notifier};

use gakode_contracts::{Attention, Chats, ModelRegistry, Projects, SettingsHandle, Terminals};
use gakode_core::Paths;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct DaemonParts {
    pub settings: Arc<SettingsHandle>,
    pub models: Arc<dyn ModelRegistry>,
    pub projects: Arc<dyn Projects>,
    pub chats: Arc<dyn Chats>,
    pub attention: Arc<dyn Attention>,
    pub terminals: Arc<dyn Terminals>,
}

/// Runs the daemon with the real desktop notification bus. See [`serve`] for a
/// variant that accepts a test `Notifier`.
pub async fn run(
    paths: Paths,
    parts: DaemonParts,
    shutdown: CancellationToken,
) -> Result<(), DaemonError> {
    serve(
        paths,
        parts,
        shutdown,
        Arc::new(notify::ZbusNotifier::new()),
    )
    .await
}

/// Runs the daemon with the given `Notifier`. Exposed so tests can observe
/// notifications through a fake instead of a real D-Bus session.
pub async fn serve(
    paths: Paths,
    parts: DaemonParts,
    shutdown: CancellationToken,
    notifier: Arc<dyn Notifier>,
) -> Result<(), DaemonError> {
    server::serve(paths, parts, shutdown, notifier).await
}
