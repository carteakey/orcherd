//! Typed errors for `orcherd-cli`.

use thiserror::Error;

/// Crate-wide result alias for `orcherd-cli`.
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Errors produced by `orcherd-cli` command handlers, daemon loops, and local I/O.
#[derive(Debug, Error)]
pub enum Error {
    #[error("{0}")]
    Core(#[from] orcherd_core::Error),

    #[error("{0}")]
    Hc(#[from] orcherd_hc::Error),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("failed to read project config `{path}`: {source}", path = path.display())]
    ConfigRead {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse project config `{path}`: {source}", path = path.display())]
    ConfigParse {
        path: std::path::PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("invalid project config `{path}`: {detail}", path = path.display())]
    ConfigInvalid {
        path: std::path::PathBuf,
        detail: String,
    },

    #[error("usage error: {0}")]
    Usage(String),

    #[error("{0}")]
    Message(String),
}

impl Error {
    pub fn message(msg: impl Into<String>) -> Self {
        Self::Message(msg.into())
    }
}

impl From<String> for Error {
    fn from(msg: String) -> Self {
        Self::Message(msg)
    }
}

impl From<Error> for String {
    fn from(err: Error) -> Self {
        err.to_string()
    }
}
