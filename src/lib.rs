//! [DuckDB](https://duckdb.org) for [Laravel Rust](https://crates.io/crates/laravel-rust):
//! analytics queries next to the application's own database, in the same words as `db::`.
//!
//! ```no_run
//! use laravel_duckdb as duck;
//!
//! #[derive(duck::FromRow)]
//! struct Hits {
//!     path: String,
//!     hits: i64,
//! }
//!
//! # async fn report(since: jiff::Timestamp) -> duck::Result<()> {
//! duck::query!("CREATE TABLE IF NOT EXISTS events (path VARCHAR, created_at TIMESTAMP)").statement().await?;
//!
//! let rows = duck::query!("SELECT path, count(*) AS hits FROM events WHERE created_at > {since} GROUP BY path")
//!     .heavy()
//!     .select_as::<Hits>()
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! Add it to the application with [`RegistersDuckDb::duckdb`], and set `DUCKDB_PATH`
//! ([`DuckDbConfig`] lists every setting).
//!
//! # One process owns the file
//!
//! DuckDB lets one process at a time open a database file. In a Laravel Rust application that
//! process is the server: it opens the files as it starts, runs every query on threads of its
//! own, and checkpoints and closes them as it stops. Another process (a queue worker, a
//! scheduled task, a command) that opens the file while the server runs gets
//! [`Error::Locked`] with the server's PID; [`is_owner`] tells a command which case it's in.
//!
//! # Threads
//!
//! Each connection has one writer thread and two lanes of readers, each thread with its own
//! connection to the database. Writes and [`transaction`]s run one at a time on the writer;
//! reads run on the quick lane, or on the heavy lane after [`Query::heavy`], so a slow report
//! never holds up a page. Dropping a query's future cancels the query in DuckDB, and
//! `DUCKDB_QUERY_TIMEOUT` caps how long one may take.
//!
//! # Fast inserts
//!
//! [`append`] queues rows and returns at once; the writer writes them in batches through
//! DuckDB's appender, every `DUCKDB_FLUSH_EVERY` or `DUCKDB_FLUSH_ROWS`, whichever comes first.
//! [`flush`] waits until they're written. A crash loses the rows not written yet; a server that
//! stops normally writes them all, within its `SERVER_SHUTDOWN_TIMEOUT`.

mod app;
mod append;
mod config;
mod database;
mod error;
mod job;
mod manager;
mod query;
mod row;
mod transaction;
mod value;
mod writer;

pub use crate::app::{RegistersDuckDb, close, is_owner};
pub use crate::append::{IntoRow, append, flush};
pub use crate::config::{AccessMode, ConnectionConfig, DuckDbConfig, MemoryLimit, Storage};
pub use crate::error::{Error, Result};
pub use crate::query::{Connection, Query, connection};
pub use crate::row::{ColumnIndex, FromRow, Row};
pub use crate::transaction::{Transaction, transaction, transaction_with_attempts};
pub use crate::value::{Decode, Encode, Json, Param};

/// Derives [`FromRow`](trait@FromRow): see that trait.
pub use laravel_duckdb_macros::FromRow;

/// Derives [`IntoRow`](trait@IntoRow): see that trait.
pub use laravel_duckdb_macros::IntoRow;

/// Builds a [`Query`] from SQL, binding `{value}` to the variable `value` in scope.
///
/// The rules are those of Laravel Rust's `db::query!`:
///
/// - `{value}` and `{user.id}` bind a variable or one of its fields as a parameter, never as SQL
///   text, so a value can't change the query;
/// - `{...ids}` binds each item of a collection, separated by commas, such as in `IN (...)`;
/// - `{{` and `}}` write literal braces, such as in a struct literal `{{'a': 1}}`;
/// - bindings can't appear inside quotes or comments, and `?` or `$1` parameters are refused.
///
/// A first argument picks a named [`connection`], or the [`Transaction`] to run in:
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// # async fn example(id: i64, ids: Vec<i64>) -> laravel::Result<()> {
/// duck::query!("DELETE FROM events WHERE id = {id}").execute().await?;
/// let rows = duck::query!("SELECT * FROM events WHERE id IN ({...ids})").select().await?;
/// let count = duck::query!(duck::connection("archive")?, "SELECT count(*) FROM events")
///     .scalar::<i64>()
///     .await?;
/// duck::transaction(async |tx| {
///     duck::query!(tx, "DELETE FROM events WHERE id = {id}").execute().await?;
///     Ok(())
/// })
/// .await?;
/// # Ok(())
/// # }
/// ```
pub use laravel_duckdb_macros::query;
