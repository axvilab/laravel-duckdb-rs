//! `duck::Error`: what can go wrong with DuckDB, as values a caller can match.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::errors::Status;

/// A result whose error is a [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Something DuckDB couldn't do. It converts into `laravel::Error` with `?`, as a `500`.
#[derive(Debug, Clone, PartialEq, Eq, Status)]
#[status(500)]
#[non_exhaustive]
pub enum Error {
    /// Another process holds the database file open, so this one can't open it. Only one
    /// process can, usually the server; run the work there.
    Locked {
        /// The process that holds the file, when DuckDB names it.
        pid: Option<u32>,
        /// The file.
        path: PathBuf,
    },
    /// The query didn't finish within the connection's `query_timeout`, and was cancelled.
    Timeout(Duration),
    /// The query was cancelled while it ran, such as when the connection closed.
    Cancelled,
    /// The connection is closed: the application is stopping.
    Closed,
    /// No connection has this name in [`DuckDbConfig`](crate::DuckDbConfig).
    UnknownConnection(String),
    /// A column is missing or its value doesn't read as the type asked for.
    Decode {
        /// The column, by name or position, as it was asked for.
        column: String,
        /// What went wrong.
        message: String,
    },
    /// DuckDB refused the query or the connection, with its message.
    Query(String),
}

impl Error {
    /// A decode error for `column`.
    pub(crate) fn decode(column: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Decode {
            column: column.into(),
            message: message.into(),
        }
    }

    /// The error of a failed open of `path`: [`Error::Locked`] when another process holds it.
    pub(crate) fn opening(error: &duckdb::Error, path: &Path) -> Self {
        let message = error.to_string();
        if !message.contains("Could not set lock on file") {
            return Self::Query(message);
        }

        Self::Locked {
            pid: lock_holder(&message),
            path: path.to_owned(),
        }
    }
}

/// The PID in DuckDB's `Conflicting lock is held in <program> (PID 123) by user ...`.
fn lock_holder(message: &str) -> Option<u32> {
    let (_, rest) = message.split_once("(PID ")?;
    let (pid, _) = rest.split_once(')')?;

    pid.trim().parse().ok()
}

impl From<duckdb::Error> for Error {
    fn from(error: duckdb::Error) -> Self {
        let message = error.to_string();
        if message.starts_with("INTERRUPT Error") {
            return Self::Cancelled;
        }

        Self::Query(message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked { pid: Some(pid), path } => write!(
                f,
                "the DuckDB file {} is open in another process (PID {pid}); run this in that process",
                path.display()
            ),
            Self::Locked { pid: None, path } => write!(
                f,
                "the DuckDB file {} is open in another process; run this in that process",
                path.display()
            ),
            Self::Timeout(after) => write!(f, "the DuckDB query didn't finish in {after:?} and was cancelled"),
            Self::Cancelled => f.write_str("the DuckDB query was cancelled"),
            Self::Closed => f.write_str("the DuckDB connection is closed"),
            Self::UnknownConnection(name) => write!(f, "there's no DuckDB connection named `{name}`"),
            Self::Decode { column, message } => write!(f, "the DuckDB column `{column}` can't be read: {message}"),
            Self::Query(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_holder_is_read_from_duckdbs_message() {
        let message = "IO Error: Could not set lock on file \"/srv/app.duckdb\": Conflicting lock is held in \
                       /srv/app (PID 750187) by user www. See also https://duckdb.org/docs/current/connect/concurrency";

        assert_eq!(lock_holder(message), Some(750_187));
        assert_eq!(lock_holder("Conflicting lock is held in /srv/app by user www"), None);
    }
}
