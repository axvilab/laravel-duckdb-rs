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
//! [`QueryBuilder`] puts a query together at run time, for conditions that are there only when a
//! filter is set, or a sort column a request picks; it builds the same [`Query`].
//!
//! Add it to the application with [`RegistersDuckDb::duckdb`], and set `DUCKDB_PATH`
//! ([`DuckDbConfig`] lists every setting).
//!
//! # Migrations
//!
//! [`migrations!`] compiles a directory of migrations into the binary. They run forward, in name
//! order, on the default connection as it opens, before its first query, and the
//! `duckdb:migrate` commands run them by hand.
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
//!
//! # Retention and compaction
//!
//! [`Retention`] rules delete old rows in the server, and [`DuckDb::compaction`] copies the file
//! into a new one without the space they left; `duckdb:compact` does that by hand.
//!
//! # The application's database
//!
//! With the `postgres`, `sqlite` or `mysql` feature, `attach_app_database` attaches the
//! application's own database as `app`, read-only, and `duckdb:archive` moves a table's old rows
//! from it into Parquet files. DuckDB loads only the [`Extension`]s the config names, installed
//! ahead of time with `duckdb:extensions:install`.
//!
//! # Time series
//!
//! A `jiff::Span` binds as an `INTERVAL`, so `time_bucket({every}, viewed_at)` takes
//! `5.minutes()`, and an `INTERVAL` column reads back as a `Span`.
//!
//! # Rust functions in SQL
//!
//! [`DuckDb::function`] lets SQL call a Rust function by name, on every connection.
//!
//! # Search
//!
//! A [`SearchIndex`] is DuckDB's full-text index on a table, with the `fts` [`Extension`],
//! built as the database opens and kept current by DuckDB on inserts, appends and deletes;
//! [`search`] returns the rows that match a text, best first, and [`rebuild_search_index`]
//! builds an index again after updates. A `Vec<f32>` or `[f32; N]` binds as a `FLOAT[N]`
//! array and reads back from one, for nearest neighbours with `array_cosine_distance`.
//!
//! # Exports
//!
//! [`export`] writes a query's rows into a Parquet, CSV or JSON file inside the directories
//! [`DuckDbConfig::allow_directory`] allows.
//!
//! # Security
//!
//! Once a database is open, its SQL reaches only the files in those directories, no other
//! database or URL, and can't change DuckDB's settings;
//! [`ConnectionConfig::allow_external_access`] and [`ConnectionConfig::unlock_configuration`]
//! open a connection up.
//!
//! # Tracing and tests
//!
//! Each query runs in the framework's `db_query` span, with `db.system.name = "duckdb"` and its
//! SQL without values, and [`listen`] hears each one that succeeds.
//! [`RegistersDuckDb::refresh_duckdb`] gives each test application a migrated database of its own
//! in memory.

mod app;
mod append;
#[cfg(feature = "app-database")]
mod archive;
#[cfg(feature = "app-database")]
mod attach;
mod builder;
mod commands;
mod config;
mod database;
mod error;
mod export;
mod extension;
mod function;
mod job;
mod maintenance;
mod manager;
mod migrations;
mod query;
mod row;
mod search;
mod sql;
mod trace;
mod transaction;
mod value;
mod writer;

pub use crate::app::{DuckDb, DuckDbRegistrar, RegistersDuckDb, close, is_owner};
pub use crate::append::{IntoRow, append, flush};
#[cfg(feature = "app-database")]
pub use crate::attach::attach_app_database;
pub use crate::builder::QueryBuilder;
pub use crate::config::{AccessMode, ByteSize, ConnectionConfig, DuckDbConfig, Storage};
pub use crate::error::{Error, Result};
pub use crate::export::{Format, export};
pub use crate::extension::Extension;
pub use crate::function::{FunctionArg, FunctionOutput, ScalarFunction};
pub use crate::maintenance::{Retention, RetentionTable};
pub use crate::migrations::Migrations;
#[doc(hidden)]
pub use crate::migrations::{Migration as __Migration, Step as __Step, StepFuture as __StepFuture};
pub use crate::query::{Connection, Query, connection};
pub use crate::row::{ColumnIndex, FromRow, Row};
pub use crate::search::{Search, SearchIndex, SearchIndexTable, Stemmer, Stopwords, rebuild_search_index, search};
pub use crate::trace::{QueryInfo, listen};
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

/// Compiles a directory of DuckDB migrations into the binary, and defines a function that
/// returns them as [`Migrations`], in the shape of Laravel Rust's `laravel::db::migrations!`.
///
/// ```ignore
/// laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb");
///
/// Application::configure().duckdb(|duck| {
///     duck.migrations(duck_migrations());
/// })
/// ```
///
/// The path is relative to the crate's `Cargo.toml`. Each `.rs` file directly in the directory
/// is a migration, named by its file name without `.rs`; they run in name order, so
/// `make:duckdb-migration` starts each name with the time. A migration has one `migrate`
/// function, which runs in a transaction with its record in the `duckdb_migrations` table:
///
/// ```ignore
/// // database/duckdb/2026_12_18_120000_create_page_views_table.rs
/// use laravel_duckdb as duck;
///
/// pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
///     duck::query!(tx, "CREATE TABLE page_views (path VARCHAR NOT NULL, viewed_at TIMESTAMP NOT NULL)")
///         .statement()
///         .await?;
///
///     Ok(())
/// }
/// ```
///
/// A `migrate` that takes `&duck::Connection` instead runs without a transaction, and is recorded
/// once it returns `Ok`; when it fails halfway, the next run starts it from the top again.
///
/// Migrations only run forward: there's no `down`. Add the directory to `build.rs`, so a new
/// file rebuilds the crate: `println!("cargo::rerun-if-changed=database/duckdb");`.
///
/// A migration's queries reach the database that's opening because they run in the
/// migration's task. Don't query DuckDB from a task the migration starts with `tokio::spawn`:
/// that query waits for the open, which waits for the migration, which never ends.
pub use laravel_duckdb_macros::migrations;
