//! Keeping the default database small: [`Retention`] deletes old rows, and compaction copies
//! the file into a new one without the space they left.
//!
//! Both run in the server, which owns the file, as ticks: a scheduled command would find the
//! file held by the server.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::ZonedDateTimeArithmetic;
use jiff::tz::TimeZone;

use crate::database::standalone;
use crate::sql::{identifier, literal, table};
use crate::value::Encode;
use crate::writer::checkpoint;
use crate::{Error, Result};

/// How often a retention rule runs, unless [`Retention::every`] says otherwise.
const RETENTION_EVERY: Duration = Duration::from_hours(1);

/// The table a [`Retention`] rule deletes old rows from, until [`keep`](Self::keep) says how
/// old. Start it with [`Retention::table`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a retention rule needs `keep(..)`"]
pub struct RetentionTable {
    table: String,
    column: String,
}

impl RetentionTable {
    /// Reads a row's age from `column`, instead of `created_at`. The column holds a
    /// `TIMESTAMP`, `TIMESTAMPTZ` or `DATE`.
    pub fn column(mut self, column: impl Into<String>) -> Self {
        self.column = column.into();

        self
    }

    /// Keeps the rows younger than `age`, such as `7.days()` with `laravel::time::ToSpan`,
    /// or a `Duration`, and deletes the others.
    pub fn keep(self, age: impl Into<ZonedDateTimeArithmetic>) -> Retention {
        Retention {
            table: self.table,
            column: self.column,
            keep: exact(age),
            every: RETENTION_EVERY,
        }
    }
}

/// A rule that deletes a table's old rows from the default connection, in the server, once an
/// hour unless [`every`](Self::every) says otherwise:
///
/// ```no_run
/// use laravel::Application;
/// use laravel::time::ToSpan;
/// use laravel_duckdb::{RegistersDuckDb, Retention};
///
/// # let _ =
/// Application::configure().duckdb(|duck| {
///     duck.retention(Retention::table("events").column("created_at").keep(7.days()));
/// })
/// # ;
/// ```
///
/// Each run deletes the rows whose column is older than the age and checkpoints, so
/// the file reuses their space for new rows. The file doesn't shrink: [compaction](
/// crate::DuckDb::compaction) gives the space back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retention {
    table: String,
    column: String,
    keep: Duration,
    every: Duration,
}

impl Retention {
    /// The table, such as `events` or `analytics.events`, whose old rows the rule deletes.
    pub fn table(table: impl Into<String>) -> RetentionTable {
        RetentionTable {
            table: table.into(),
            column: "created_at".to_owned(),
        }
    }

    /// Runs the rule every `interval` instead of once an hour. The server looks every minute,
    /// so shorter intervals run once a minute.
    #[must_use]
    pub fn every(mut self, interval: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.every = exact(interval);

        self
    }

    /// How often the rule runs.
    pub(crate) const fn interval(&self) -> Duration {
        self.every
    }

    /// Deletes the rows older than the rule keeps, at `now`, and returns how many it deleted.
    pub(crate) fn run(&self, connection: &duckdb::Connection, now: jiff::Timestamp) -> Result<u64> {
        let cutoff = now
            .checked_sub(self.keep)
            .map_err(|error| Error::Query(format!("the retention of `{}` can't count back: {error}", self.table)))?;
        let sql = format!(
            "DELETE FROM {} WHERE {} < ?",
            table(&self.table),
            identifier(&self.column)
        );
        let deleted = connection.execute(&sql, [cutoff.encode().into_value()?])?;

        Ok(u64::try_from(deleted).unwrap_or(u64::MAX))
    }
}

/// Runs the due rules on the writer's connection, then checkpoints once if one deleted rows.
/// Returns each rule's table and outcome.
pub(crate) fn retain(
    connection: &duckdb::Connection,
    rules: &[Retention],
    now: jiff::Timestamp,
) -> Result<Vec<(String, Result<u64>)>> {
    let outcomes: Vec<_> = rules
        .iter()
        .map(|rule| (rule.table.clone(), rule.run(connection, now)))
        .collect();
    if outcomes.iter().any(|(_, deleted)| matches!(deleted, Ok(1..))) {
        checkpoint(connection)?;
    }

    Ok(outcomes)
}

/// `interval` as an exact length of time, its calendar units counted from now in UTC.
pub(crate) fn exact(interval: impl Into<ZonedDateTimeArithmetic>) -> Duration {
    let now = jiff::Timestamp::now().to_zoned_datetime(TimeZone::UTC);
    let Ok(later) = now.checked_add(interval) else {
        return Duration::MAX;
    };

    Duration::try_from(later.timestamp().duration_since(now.timestamp())).unwrap_or(Duration::ZERO)
}

/// The sizes of a file before and after a compaction, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Compacted {
    pub(crate) before: u64,
    pub(crate) after: u64,
}

/// The write-ahead log next to the database file `path`.
pub(crate) fn wal(path: &Path) -> PathBuf {
    let mut wal = path.as_os_str().to_owned();
    wal.push(".wal");

    wal.into()
}

/// The size of the file at `path`, or 0 when there's none.
pub(crate) fn size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |metadata| metadata.len())
}

/// When the file at `path` was last compacted, as far as the file tells: when it was made,
/// since a compaction makes a new one. `None` when the file system doesn't record it.
pub(crate) fn made_at(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|metadata| metadata.created()).ok()
}

/// Copies the closed database at `path` into a new file and puts that in its place. Blocking.
///
/// The copy holds every table, view, macro, sequence and type, without the space deleted rows
/// left. It's written next to the file, synced, and renamed over it, so a crash leaves either
/// the old file or the new one. `prepare` runs on the database that makes the copy first, such
/// as to attach a database that views read from.
pub(crate) fn compact(
    path: &Path,
    extensions: Option<&Path>,
    prepare: impl FnOnce(&duckdb::Connection) -> Result<()>,
) -> Result<Compacted> {
    if size(&wal(path)) > 0 {
        return Err(Error::Query(format!(
            "the write-ahead log of {} isn't empty after the checkpoint, so it wasn't compacted",
            path.display()
        )));
    }
    let before = size(path);
    let mut copy = path.as_os_str().to_owned();
    copy.push(".compacting");
    let copy = PathBuf::from(copy);
    remove_copy(&copy)?;

    let copied = copy_database(path, &copy, extensions, prepare);
    if let Err(error) = copied {
        let _ = remove_copy(&copy);
        return Err(error);
    }
    File::open(&copy)
        .and_then(|file| file.sync_all())
        .and_then(|()| fs::rename(&copy, path))
        .and_then(|()| sync_directory(path))
        .map_err(|error| {
            Error::Query(format!(
                "the compacted copy of {} wasn't put in place: {error}",
                path.display()
            ))
        })?;

    Ok(Compacted {
        before,
        after: size(path),
    })
}

fn copy_database(
    path: &Path,
    copy: &Path,
    extensions: Option<&Path>,
    prepare: impl FnOnce(&duckdb::Connection) -> Result<()>,
) -> Result<()> {
    let connection = standalone(extensions)?;
    prepare(&connection)?;
    connection.execute_batch(&format!(
        "ATTACH {} AS compact_source (READ_ONLY);
         ATTACH {} AS compact_target;
         COPY FROM DATABASE compact_source TO compact_target;
         DETACH compact_source;
         DETACH compact_target;",
        literal(&path.to_string_lossy()),
        literal(&copy.to_string_lossy()),
    ))?;

    Ok(())
}

/// Removes a copy a failed compaction left, and its write-ahead log.
fn remove_copy(copy: &Path) -> Result<()> {
    for file in [copy.to_owned(), wal(copy)] {
        match fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::Query(format!("{} can't be removed: {error}", file.display()))),
        }
    }

    Ok(())
}

/// Makes a rename in the directory of `path` survive a crash.
fn sync_directory(path: &Path) -> std::io::Result<()> {
    let Some(directory) = path.parent() else {
        return Ok(());
    };

    File::open(directory)?.sync_all()
}
