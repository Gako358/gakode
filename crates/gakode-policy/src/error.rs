use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("cannot read {0}: {1}")]
    Io(PathBuf, String),
    #[error("{0}")]
    FrontMatter(String),
    #[error("{0}: unknown front matter key {1:?}")]
    UnknownFrontMatterKey(String, String),
    #[error("{0}: set the model in a profile")]
    ModelInFrontMatter(String),
    #[error("unknown profile {0:?}")]
    UnknownProfile(String),
    #[error("model {model} is not allowed by profile {profile:?}; allowed models: {allowed}")]
    ModelNotAllowed {
        profile: String,
        model: String,
        allowed: String,
    },
    #[error("invalid regex {0:?}: {1}")]
    Regex(String, String),
}
