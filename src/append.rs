//! Fast inserts: [`append`] queues rows for the writer, which writes them in batches through
//! DuckDB's appender; [`flush`] waits until they're written.

use crate::query::database;
use crate::transaction::joined;
use crate::writer::Batch;
use crate::{Encode, Error, Param, Result};

/// A type that [`append`] writes as a table row.
///
/// Deriving it writes each named field into the column with the same name;
/// `#[db(rename = "column")]` writes a field into a column with another name, and `#[db(json)]`
/// writes any `serde::Serialize` type as JSON. An `Option` field writes `None` as NULL. Columns
/// the struct doesn't name get their default, or NULL. The attributes are those of
/// [`FromRow`](crate::FromRow), so one struct can derive both:
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// #[derive(duck::FromRow, duck::IntoRow)]
/// struct Event {
///     path: String,
///     #[db(rename = "status_code")]
///     status: Option<i32>,
///     #[db(json)]
///     tags: Vec<String>,
/// }
/// ```
///
/// A tuple of types that [`Encode`] fills every column of the table, in the table's order.
pub trait IntoRow {
    /// The columns [`values`](Self::values) fills, in order, or `None` for every column of the
    /// table in the table's order.
    fn columns() -> Option<&'static [&'static str]>;

    /// The row's values, one per column.
    fn values(&self) -> Vec<Param>;
}

impl<T: IntoRow + ?Sized> IntoRow for &T {
    fn columns() -> Option<&'static [&'static str]> {
        T::columns()
    }

    fn values(&self) -> Vec<Param> {
        (**self).values()
    }
}

macro_rules! tuple_into_row {
    ($(($($item:ident $index:tt),+)),+) => { $(
        impl<$($item: Encode),+> IntoRow for ($($item,)+) {
            fn columns() -> Option<&'static [&'static str]> {
                None
            }

            fn values(&self) -> Vec<Param> {
                vec![$(self.$index.encode()),+]
            }
        }
    )+ };
}

tuple_into_row!(
    (A 0),
    (A 0, B 1),
    (A 0, B 1, C 2),
    (A 0, B 1, C 2, D 3),
    (A 0, B 1, C 2, D 3, E 4),
    (A 0, B 1, C 2, D 3, E 4, F 5),
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6),
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
);

/// Queues `rows` for the table `table` on the default connection, and returns without waiting
/// for them to be written.
///
/// The writer writes appended rows in batches, through DuckDB's appender, which is much faster
/// than one `INSERT` per row: every `DUCKDB_FLUSH_EVERY`, or as soon as `DUCKDB_FLUSH_ROWS` rows
/// wait, whichever comes first. Until then, reads don't see them; [`flush`] waits until they're
/// written. A write query, a transaction and closing the connection write them first.
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// #[derive(duck::IntoRow)]
/// struct PageView {
///     path: String,
///     at: jiff::Timestamp,
/// }
///
/// # async fn track(path: String) -> duck::Result<()> {
/// duck::append("page_views", [PageView { path, at: jiff::Timestamp::now() }]).await?;
/// # Ok(())
/// # }
/// ```
///
/// A row DuckDB refuses, such as for a missing table or a value of the wrong type, is lost with
/// the rest of its batch; the loss is logged, and the next [`flush`] returns it as an error.
/// Rows aren't part of a [`transaction`](crate::transaction) that's running: they're written
/// after it ends, whether it commits or not.
///
/// On a crash, appended rows not written yet are lost: at most `DUCKDB_FLUSH_EVERY` of them,
/// plus those in the queue. A server that stops normally writes them all first.
///
/// # Errors
///
/// Returns [`Error::QueueFull`] when the rows don't fit in the queue (`DUCKDB_QUEUE_ROWS`), and
/// then queues none of them; an error when a value can't be encoded, such as JSON that doesn't
/// serialize, or when the connection can't be opened.
pub fn append<T: IntoRow>(table: &str, rows: impl IntoIterator<Item = T>) -> impl Future<Output = Result<()>> + Send {
    queue(None, batch(table, rows))
}

/// Waits until every row [`append`]ed to the default connection before it is written, so
/// reads see them.
///
/// # Errors
///
/// Returns the error of appended rows that were lost since the last flush; an error when it's
/// called inside a [`transaction`](crate::transaction) on the same connection, which holds the
/// writer until it ends; or when the connection can't be opened.
pub async fn flush() -> Result<()> {
    flush_on(None).await
}

/// The rows as a batch for `table`, encoded now, so the future that queues them holds only
/// values.
pub(crate) fn batch<T: IntoRow>(table: &str, rows: impl IntoIterator<Item = T>) -> Result<Batch> {
    let rows = rows
        .into_iter()
        .map(|row| row.values().into_iter().map(Param::into_value).collect())
        .collect::<Result<_>>()?;

    Ok(Batch {
        table: table.to_owned(),
        columns: T::columns(),
        rows,
    })
}

/// Queues `batch` on the connection `connection`, or the default one.
pub(crate) async fn queue(connection: Option<String>, batch: Result<Batch>) -> Result<()> {
    let batch = batch?;
    if batch.rows.is_empty() {
        return Ok(());
    }

    database(connection.as_deref()).await?.append(batch)
}

pub(crate) async fn flush_on(connection: Option<&str>) -> Result<()> {
    let database = database(connection).await?;
    if joined(&database).is_some() {
        return Err(Error::Query(
            "`flush` can't wait inside a transaction on the same connection: the transaction holds the writer \
             until it ends"
                .to_owned(),
        ));
    }

    database.flush().await
}
