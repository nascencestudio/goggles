//! Error type shared by the whole core.
//!
//! Errors are shown to the user, so their messages must never contain secrets.
//! In particular `reqwest` errors embed the request URL, and GOG CDN URLs carry
//! access tokens, so URLs are always stripped before an error is stored.

use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not signed in")]
    NotAuthenticated,
    #[error("your GOG session has expired; please sign in again")]
    AuthExpired,
    #[error("network error: {0}")]
    Http(reqwest::Error),
    #[error("the download ended early")]
    Incomplete,
    #[error("GOG returned HTTP {0}")]
    Status(u16),
    #[error("unexpected response from GOG: {0}")]
    Api(String),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not read data: {0}")]
    Json(#[from] serde_json::Error),
    #[error("checksum mismatch for {0}; the corrupt file was deleted")]
    Checksum(String),
    #[error("refused unsafe path: {0}")]
    UnsafePath(String),
    #[error("refused URL outside GOG's servers")]
    UntrustedUrl,
    #[error("{0}")]
    Install(String),
    #[error("{0}")]
    Launch(String),
    #[error("credential store: {0}")]
    Keyring(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Busy(String),
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        // Never keep the URL: CDN links contain bearer-equivalent tokens.
        Error::Http(e.without_url())
    }
}

impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        Error::Install(format!("bad installer archive: {e}"))
    }
}

impl From<tokio::task::JoinError> for Error {
    fn from(e: tokio::task::JoinError) -> Self {
        Error::Install(format!("background task failed: {e}"))
    }
}

/// Errors cross the IPC boundary as plain strings.
impl Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
