//! `duckdb:archive`: moves a table's old rows out of the application's own database into
//! Parquet files, one directory per year and month, which DuckDB reads back with plain SQL.

use std::fs;
use std::path::{Path, PathBuf};

use duckdb::types::Value;
use laravel::console::{Console, clap};

use crate::attach::{ALIAS, AppDatabase};
use crate::database::{blocking, standalone};
use crate::manager::manager;
use crate::sql::{identifier, is_table_name, literal, table};
use crate::value::Encode;
use crate::{AccessMode, Error, Result};

/// Move a table's old rows from the application's database into Parquet files.
#[derive(clap::Parser)]
#[command(name = "duckdb:archive")]
pub(crate) struct Archive {
    /// The table in the application's database, such as `orders`.
    table: String,
    /// How old a row must be to move, such as `90d`, `6 months` or `1y`.
    #[arg(long, value_name = "AGE")]
    older_than: jiff::Span,
    /// The column that holds each row's time.
    #[arg(long, default_value = "created_at")]
    column: String,
    /// The directory the files go into, relative to the application's root.
    #[arg(long, value_name = "DIRECTORY", default_value = "storage/archive")]
    to: PathBuf,
    /// Count the rows that would move, and move none.
    #[arg(long)]
    dry_run: bool,
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
}

#[laravel::console::command]
impl Archive {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if !is_table_name(&self.table) || !is_table_name(&self.column) || self.column.contains('.') {
            return Err(laravel::Error::msg(format!(
                "`{}` or `{}` isn't a table or column name of letters, digits and underscores",
                self.table, self.column
            )));
        }
        if !self.older_than.is_positive() {
            return Err(laravel::Error::msg("--older-than must be longer than zero"));
        }
        let manager = manager().await?;
        let app = AppDatabase::from_config()?;
        let extension = app.extension();
        if !manager
            .connection_config(manager.default_connection())?
            .extensions
            .contains(&extension)
        {
            return Err(Error::ExtensionNotEnabled(extension).into());
        }
        let target = self.to.join(&self.table);
        let plan = Plan {
            directory: manager.base_path().join(&target),
            table: self.table,
            column: self.column,
            cutoff: laravel::now().checked_sub(self.older_than)?.timestamp(),
        };
        let extensions = manager.extension_directory();

        let (connection, plan, rows) = blocking(move || {
            let connection = standalone(extensions.as_deref())?;
            app.attach_standalone(&connection, AccessMode::ReadWrite)?;
            let rows = plan.count(&connection)?;
            Ok((connection, plan, rows))
        })
        .await?;
        let place = format!("`{}` older than {}", plan.table, plan.cutoff);
        if rows == 0 {
            console.info(format!("No rows of {place}: nothing to archive."));
            return Ok(0);
        }
        let counted = if rows == 1 {
            "1 row".to_owned()
        } else {
            format!("{rows} rows")
        };
        if self.dry_run {
            console.info(format!("{counted} of {place} would move to {}.", target.display()));
            return Ok(0);
        }
        if !console.confirm_to_proceed(self.force).await? {
            return Ok(1);
        }

        console.step(format!("Moving {counted} of {place}..."));
        blocking(move || plan.move_rows(&connection, rows)).await?;
        console.success(format!("{counted} archived to {}.", target.display()));

        Ok(0)
    }
}

/// What to archive.
struct Plan {
    table: String,
    column: String,
    /// Rows older than this move.
    cutoff: jiff::Timestamp,
    /// The table's directory of files.
    directory: PathBuf,
}

impl Plan {
    /// The rows that would move.
    fn count(&self, connection: &duckdb::Connection) -> Result<u64> {
        let sql = format!(
            "SELECT count(*) FROM {} WHERE {}",
            self.source(),
            self.filter(connection)?
        );

        Ok(connection.query_row(&sql, [self.cutoff()?], |row| row.get(0))?)
    }

    /// Writes the old rows into Parquet files, checks the files hold them all, and deletes them
    /// from the table, in one transaction. On any difference from `expected`, the transaction
    /// rolls back and the files of this run are removed.
    fn move_rows(&self, connection: &duckdb::Connection, expected: u64) -> Result<()> {
        let run = format!("archive_{}", jiff::Timestamp::now().as_nanosecond());
        fs::create_dir_all(&self.directory)
            .map_err(|error| Error::Query(format!("{} can't be made: {error}", self.directory.display())))?;
        connection.execute_batch("BEGIN TRANSACTION")?;

        let moved = self.copy_and_delete(connection, &run, expected);
        let ended = match moved {
            Ok(()) => connection.execute_batch("COMMIT").map_err(Error::from),
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK");
                Err(error)
            }
        };
        if ended.is_err() {
            remove_run(&self.directory, &run);
        }

        ended
    }

    fn copy_and_delete(&self, connection: &duckdb::Connection, run: &str, expected: u64) -> Result<()> {
        let filter = self.filter(connection)?;
        let time = format!("CAST({} AS TIMESTAMP)", identifier(&self.column));
        let copy = format!(
            "COPY (SELECT *, year({time}) AS year, month({time}) AS month FROM {} WHERE {filter}) TO {} \
             (FORMAT parquet, COMPRESSION zstd, PARTITION_BY (year, month), APPEND, FILENAME_PATTERN {})",
            self.source(),
            literal(&self.directory.to_string_lossy()),
            literal(&format!("{run}_{{uuid}}")),
        );
        let copied = connection.execute(&copy, [self.cutoff()?])?;
        let files = self.directory.join("**").join(format!("{run}_*.parquet"));
        let written: u64 = connection.query_row(
            "SELECT count(*) FROM read_parquet(?)",
            [files.to_string_lossy()],
            |row| row.get(0),
        )?;
        check("written", u64::try_from(copied).unwrap_or(u64::MAX), expected)?;
        check("read back from the files", written, expected)?;

        let delete = format!("DELETE FROM {} WHERE {filter}", self.source());
        let deleted = connection.execute(&delete, [self.cutoff()?])?;

        check("deleted", u64::try_from(deleted).unwrap_or(u64::MAX), expected)
    }

    /// The table in the attached database.
    fn source(&self) -> String {
        format!("{ALIAS}.{}", table(&self.table))
    }

    /// The condition on the time column; a column of text, as SQLite has, is read as a time.
    fn filter(&self, connection: &duckdb::Connection) -> Result<String> {
        let column = identifier(&self.column);
        let kind: String = connection.query_row(
            &format!(
                "SELECT column_type FROM (DESCRIBE SELECT {column} FROM {})",
                self.source()
            ),
            [],
            |row| row.get(0),
        )?;
        if kind == "VARCHAR" {
            return Ok(format!("CAST({column} AS TIMESTAMP) < ?"));
        }

        Ok(format!("{column} < ?"))
    }

    fn cutoff(&self) -> Result<Value> {
        self.cutoff.encode().into_value()
    }
}

/// Fails when `actual` rows, `what`, aren't the `expected` ones.
fn check(what: &str, actual: u64, expected: u64) -> Result<()> {
    if actual == expected {
        return Ok(());
    }

    Err(Error::Query(format!(
        "{actual} rows were {what} instead of {expected}, so nothing was archived; the table changed while it ran"
    )))
}

/// Removes the files of the run `run` under `directory`; what can't be removed stays.
fn remove_run(directory: &Path, run: &str) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_run(&path, run);
        } else if entry.file_name().to_string_lossy().starts_with(run) {
            let _ = fs::remove_file(&path);
        }
    }
}
