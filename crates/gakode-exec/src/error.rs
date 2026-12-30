use thiserror::Error;

#[derive(Debug, Error)]
pub enum ExecError {
    #[error("invalid matcher for hook {name}: {source}")]
    Matcher {
        name: String,
        #[source]
        source: Box<fancy_regex::Error>,
    },
}
