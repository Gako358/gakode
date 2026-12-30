//! Credential store, GitHub Copilot device login and token renewal, API key
//! login, and the model registry (IF-04).

mod copilot;
mod error;
mod key_login;
mod registry;
mod store;

pub use copilot::{
    CopilotEndpoints, CopilotModelEntry, CopilotSession, DeviceCode, login_copilot,
    login_copilot_with_endpoints,
};
pub use error::AccountError;
pub use key_login::login_key;
pub use registry::Accounts;
