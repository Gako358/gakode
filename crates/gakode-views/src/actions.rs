use std::path::PathBuf;

use gakode_contracts::{ClientRequest, OpenMode};
use gakode_core::sanitize;
use gakode_tui::{Action, Place, Then};

/// Opening a project unjailed always needs a confirmation: an unjailed agent can reach the
/// daemon socket directly, because the socket is not mounted in the jail.
pub fn confirm_unjailed(name: &str, root: PathBuf) -> Action {
    let name = sanitize(name).into_owned();
    Action::Confirm {
        text: format!(
            "Open {name} unjailed? Its agent can reach the gakode daemon socket directly, with no sandbox."
        ),
        yes: vec![Action::Request {
            req: ClientRequest::ProjectOpen {
                root,
                mode: OpenMode::Unjailed { confirmed: true },
            },
            then: Then::Open {
                place: Place::Current,
            },
        }],
    }
}
