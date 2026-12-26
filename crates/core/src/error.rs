//! What can go wrong. The wording shown to the user lives in the manager.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Windows did not say where a user folder is.
    #[error("environment variable {0} is not set")]
    MissingEnv(&'static str),
    /// Reading or writing a file or folder failed.
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A JSON file of ours cannot be read or produced.
    #[error("cannot process JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// Something else kept writing to the file, so it was not overwritten.
    #[error("{0} changed while it was being saved")]
    ChangedOnDisk(PathBuf),
    /// No listed server has this id.
    #[error("no server with id {0}")]
    UnknownServer(String),
    /// A server with this id or folder is in the list already.
    #[error("already in the server list: {0}")]
    AlreadyListed(String),
    /// The folder lies inside a listed server's folder, or holds one.
    #[error("{dir} and the listed server folder {listed} are inside one another")]
    Nested { dir: PathBuf, listed: PathBuf },
    /// The folder already has a `server.json` this call did not write.
    #[error("{0} already has a server.json")]
    ConfigExists(PathBuf),
    /// The server is being moved to the Recycle Bin.
    #[error("server {0} is being moved to the Recycle Bin")]
    Busy(String),
    /// The folder could not be moved to the Recycle Bin.
    #[error("cannot move {path} to the Recycle Bin: {reason}")]
    Trash { path: PathBuf, reason: String },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
