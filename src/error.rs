//! `duck::Error`: what can go wrong with DuckDB, as values a caller can match.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::errors::Status;

use crate::Extension;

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
    /// The work didn't finish in time and was cancelled: a query within the connection's
    /// `query_timeout`, or closing within the server's `shutdown_timeout`.
    Timeout(Duration),
    /// The query was cancelled while it ran, such as when the connection closed.
    Cancelled,
    /// The connection is closed: the application is stopping.
    Closed,
    /// Another transaction changed the same rows and hasn't committed yet, so DuckDB refused this
    /// change. Running the transaction again usually succeeds;
    /// [`transaction_with_attempts`](crate::transaction_with_attempts) does that by itself. Holds
    /// DuckDB's message.
    Conflict(String),
    /// A transaction started inside another one on the same connection. DuckDB has no
    /// savepoints, so a transaction can't nest.
    NestedTransaction,
    /// The rows didn't fit in the connection's append queue: the writer is behind. Nothing of the
    /// batch was queued. The queue holds `queue_rows` rows (`DUCKDB_QUEUE_ROWS`).
    QueueFull {
        /// How many rows the queue holds.
        capacity: usize,
    },
    /// A migration failed, so the database didn't open. A migration that takes a transaction
    /// rolled back; the migrations before it stay applied. The next open runs it again.
    Migration {
        /// The migration's name: its file name without `.rs`.
        name: String,
        /// The migration's error.
        message: String,
    },
    /// Migrations with these names are registered more than once, so the application doesn't
    /// start.
    DuplicateMigrations(Vec<String>),
    /// No connection has this name in [`DuckDbConfig`](crate::DuckDbConfig).
    UnknownConnection(String),
    /// The extension isn't installed, so the database that loads it didn't open. Install it
    /// with `duckdb:extensions:install`.
    ExtensionNotInstalled(Extension),
    /// The work needs an extension the connection doesn't load: add it with
    /// [`ConnectionConfig::extension`](crate::ConnectionConfig::extension) or
    /// `DUCKDB_EXTENSIONS`.
    ExtensionNotEnabled(Extension),
    /// No [`SearchIndex`](crate::SearchIndex) is registered for this table, so it can't be
    /// searched or rebuilt.
    UnknownSearchIndex(String),
    /// A search index couldn't be built, so the database didn't open, or the rebuild failed and
    /// the index stays as it was.
    SearchIndex {
        /// The table the index searches.
        table: String,
        /// What went wrong, mostly DuckDB's message.
        message: String,
    },
    /// The application's own database can't be attached, with the reason.
    AppDatabase(String),
    /// The path is outside the directories DuckDB may reach files in, or that
    /// [`export`](crate::export) may write into; add its directory with
    /// [`DuckDbConfig::allow_directory`](crate::DuckDbConfig::allow_directory).
    PathNotAllowed(PathBuf),
    /// A column is missing or its value doesn't read as the type asked for.
    Decode {
        /// The column, by name or position, as it was asked for.
        column: String,
        /// What went wrong.
        message: String,
    },
    /// [`QueryBuilder::push_column`](crate::QueryBuilder::push_column) was given a column that
    /// isn't one of those the code allows, or isn't a plain column name. Holds the name.
    ColumnNotAllowed(String),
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

/// DuckDB's messages for a write-write conflict: `Conflict on update!`, `Conflict on tuple
/// deletion!` and `Catalog write-write conflict on ...`.
fn is_conflict(message: &str) -> bool {
    message.contains("Conflict on ") || message.contains("write-write conflict")
}

/// The path in DuckDB's `Permission Error: Cannot access file "<path>" - file system operations
/// are disabled by configuration`, which it gives for a file outside the allowed directories.
fn refused_path(message: &str) -> Option<PathBuf> {
    let rest = message.strip_prefix("Permission Error: Cannot access ")?;
    let (_, rest) = rest.split_once('"')?;
    let (path, rest) = rest.split_once('"')?;

    rest.contains("disabled by configuration").then(|| PathBuf::from(path))
}

impl From<duckdb::Error> for Error {
    fn from(error: duckdb::Error) -> Self {
        let message = error.to_string();
        if message.starts_with("INTERRUPT Error") {
            return Self::Cancelled;
        }
        if is_conflict(&message) {
            return Self::Conflict(message);
        }
        if let Some(path) = refused_path(&message) {
            return Self::PathNotAllowed(path);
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
            Self::Timeout(after) => write!(f, "the DuckDB work didn't finish in {after:?} and was cancelled"),
            Self::Cancelled => f.write_str("the DuckDB query was cancelled"),
            Self::Closed => f.write_str("the DuckDB connection is closed"),
            Self::Conflict(message) => write!(f, "another DuckDB transaction changed the same rows: {message}"),
            Self::NestedTransaction => {
                f.write_str("a DuckDB transaction can't start inside another on the same connection")
            }
            Self::QueueFull { capacity } => write!(
                f,
                "the DuckDB append queue is full ({capacity} rows): the writer is behind, and the rows weren't queued"
            ),
            Self::Migration { name, message } => write!(f, "the DuckDB migration `{name}` failed: {message}"),
            Self::DuplicateMigrations(names) => write!(
                f,
                "DuckDB migrations are registered more than once: `{}`",
                names.join("`, `")
            ),
            Self::UnknownConnection(name) => write!(f, "there's no DuckDB connection named `{name}`"),
            Self::ExtensionNotInstalled(extension) => write!(
                f,
                "the DuckDB extension `{extension}` isn't installed; install it with `duckdb:extensions:install`"
            ),
            Self::ExtensionNotEnabled(extension) => write!(
                f,
                "the DuckDB extension `{extension}` isn't enabled; add `.extension(Extension::{extension:?})` to the \
                 connection, or `{extension}` to `DUCKDB_EXTENSIONS`"
            ),
            Self::UnknownSearchIndex(table) => write!(
                f,
                "no DuckDB search index is registered for `{table}`; register one with \
                 `duck.search_index(SearchIndex::table(\"{table}\").columns([..]))`"
            ),
            Self::SearchIndex { table, message } => {
                write!(f, "the DuckDB search index of `{table}` wasn't built: {message}")
            }
            Self::AppDatabase(message) => write!(f, "the application's database can't be attached: {message}"),
            Self::PathNotAllowed(path) => write!(
                f,
                "{} isn't in a directory DuckDB may use; allow it with `DuckDbConfig::allow_directory`",
                path.display()
            ),
            Self::Decode { column, message } => write!(f, "the DuckDB column `{column}` can't be read: {message}"),
            Self::ColumnNotAllowed(name) => write!(f, "`{name}` isn't one of the columns this DuckDB query allows"),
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

    #[test]
    fn a_file_outside_the_allowed_directories_is_read_from_duckdbs_message() {
        let message = "Permission Error: Cannot access file \"/etc/passwd\" - file system operations are disabled by \
                       configuration";

        assert_eq!(refused_path(message), Some(PathBuf::from("/etc/passwd")));
        assert_eq!(
            refused_path(
                "Permission Error: Cannot access directory \"/srv/x\" - file system operations are disabled by configuration"
            ),
            Some(PathBuf::from("/srv/x"))
        );
        assert_eq!(
            refused_path("Permission Error: Attaching Postgres databases is disabled through configuration"),
            None
        );
    }

    #[test]
    fn write_write_conflicts_are_told_apart_from_other_errors() {
        assert!(is_conflict("TransactionContext Error: Conflict on update!"));
        assert!(is_conflict("TransactionContext Error: Conflict on tuple deletion!"));
        assert!(is_conflict(
            "TransactionContext Error: Catalog write-write conflict on create with \"t\""
        ));
        assert!(!is_conflict(
            "Constraint Error: PRIMARY KEY or UNIQUE constraint violation: duplicate key \"5\""
        ));
    }
}
