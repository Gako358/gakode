use gakode_contracts::{ModelError, ModelErrorKind};

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("github denied the device login")]
    Denied,
    #[error("device login expired before it was confirmed")]
    Expired,
    #[error("login was cancelled")]
    Cancelled,
    #[error("no credentials for provider {0}")]
    NoCredentials(String),
    #[error("invalid api key for provider {0}")]
    InvalidKey(String),
    #[error("provider {0} is not configured")]
    UnknownProvider(String),
    #[error(
        "could not renew the github copilot login (status {status:?}); run `gakode login copilot`"
    )]
    CopilotRenewalFailed { status: Option<u16> },
    #[error("{0}")]
    Other(String),
}

impl From<AccountError> for ModelError {
    fn from(err: AccountError) -> Self {
        let kind = match &err {
            AccountError::Denied
            | AccountError::Expired
            | AccountError::NoCredentials(_)
            | AccountError::InvalidKey(_)
            | AccountError::CopilotRenewalFailed { .. } => ModelErrorKind::Auth,
            AccountError::Cancelled => ModelErrorKind::Cancelled,
            AccountError::Http(_) | AccountError::Io(_) => ModelErrorKind::Network,
            AccountError::UnknownProvider(_) | AccountError::Json(_) | AccountError::Other(_) => {
                ModelErrorKind::InvalidRequest
            }
        };
        ModelError {
            kind,
            status: None,
            message: err.to_string(),
        }
    }
}
