//! Transactions: [`transaction`] and [`transaction_with_attempts`], in the shapes of Laravel
//! Rust's `db::transaction`. A transaction runs on its connection's writer, which runs nothing
//! else until it ends.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::database::Database;
use crate::job::job;
use crate::query::{Query, database};
use crate::trace::traced;
use crate::writer::{BEGIN, Outcome, Step};
use crate::{Error, Result};

tokio::task_local! {
    /// The transactions the current task runs, innermost last.
    static RUNNING: Vec<Link>;
}

/// The way to a transaction running on a writer.
#[derive(Clone)]
pub(crate) struct Link {
    database: Arc<Database>,
    steps: mpsc::UnboundedSender<Step>,
}

impl Link {
    /// The database the transaction runs on.
    pub(crate) const fn database(&self) -> &Arc<Database> {
        &self.database
    }

    /// Runs `work` inside the transaction, with the connection's query timeout. Dropping the
    /// future interrupts the query, which fails the transaction.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (job, pending) = job(work);
        self.steps.send(Step::Run(job)).map_err(|_| Error::Closed)?;

        pending.wait(self.database.query_timeout()).await
    }
}

/// The transaction the current task runs on `database`, which its queries join.
pub(crate) fn joined(database: &Arc<Database>) -> Option<Link> {
    RUNNING
        .try_with(|running| {
            running
                .iter()
                .find(|link| Arc::ptr_eq(&link.database, database))
                .cloned()
        })
        .ok()
        .flatten()
}

/// A transaction that [`transaction`] runs. Queries take it as their first argument:
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// # async fn example() -> laravel::Result<()> {
/// duck::transaction(async |tx| {
///     duck::query!(tx, "DELETE FROM totals").execute().await?;
///     duck::query!(tx, "INSERT INTO totals SELECT path, count(*) FROM events GROUP BY path").execute().await?;
///     Ok(())
/// })
/// .await
/// # }
/// ```
///
/// Queries in the callback that don't take it, on the same connection, join it too. Begin and
/// end transactions with these functions, not with SQL such as `COMMIT`.
pub struct Transaction {
    link: Link,
}

impl fmt::Debug for Transaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transaction").finish_non_exhaustive()
    }
}

impl Transaction {
    #[doc(hidden)]
    pub fn __template(&mut self) -> Query<'_> {
        Query::in_transaction(self.link.clone())
    }

    /// Runs `work` inside the transaction.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.link.run(work).await
    }

    /// Commits or rolls back, and returns how long that took.
    async fn end(self, outcome: Outcome) -> Result<((), Duration)> {
        let (reply, answer) = oneshot::channel();
        self.link
            .steps
            .send(Step::End { outcome, reply })
            .map_err(|_| Error::Closed)?;

        let took = answer.await.map_err(|_| Error::Closed)??;

        Ok(((), took))
    }
}

/// Runs `callback` in a transaction on the default connection, and returns the callback's
/// value. The transaction commits when the callback returns `Ok`, and rolls back when it returns
/// an error.
///
/// It runs on the writer once the writes queued before it are done, and the rows
/// [`append`](crate::append)ed before it are written; other writes wait until it ends, while
/// reads go on, seeing the data as it was before it.
///
/// # Errors
///
/// Returns the callback's error after rolling back; [`Error::NestedTransaction`] inside another
/// transaction on the same connection, since DuckDB has no savepoints; or an error when the
/// connection can't be opened, or the transaction can't begin, commit or roll back.
pub async fn transaction<T, F>(callback: F) -> laravel::Result<T>
where
    F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T>,
{
    transaction_on(None, callback).await
}

/// Runs `callback` in a transaction on the default connection, as [`transaction`] does, and
/// runs it again from the start when it fails with [`Error::Conflict`]: another transaction
/// changed the same rows.
///
/// `attempts` counts the first attempt and must be at least 1.
///
/// # Errors
///
/// Returns an error when `attempts` is 0, an error isn't a conflict, or the last attempt fails.
pub async fn transaction_with_attempts<T, F>(attempts: u32, callback: F) -> laravel::Result<T>
where
    F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T> + Clone,
{
    transaction_with_attempts_on(None, attempts, callback).await
}

pub(crate) async fn transaction_on<T, F>(connection: Option<&str>, callback: F) -> laravel::Result<T>
where
    F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T>,
{
    run_once(database(connection).await?, callback).await
}

pub(crate) async fn transaction_with_attempts_on<T, F>(
    connection: Option<&str>,
    attempts: u32,
    callback: F,
) -> laravel::Result<T>
where
    F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T> + Clone,
{
    if attempts == 0 {
        return Err(Error::Query("a transaction needs at least 1 attempt".to_owned()).into());
    }
    let database = database(connection).await?;
    let mut attempt = 1;
    loop {
        let result = run_once(Arc::clone(&database), callback.clone()).await;
        if attempt >= attempts || !is_conflict(&result) {
            return result;
        }
        attempt += 1;
    }
}

/// Runs `callback` in one transaction on `database`, committing on `Ok`.
pub(crate) async fn run_once<T, F>(database: Arc<Database>, callback: F) -> laravel::Result<T>
where
    F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T>,
{
    if joined(&database).is_some() {
        return Err(Error::NestedTransaction.into());
    }
    let steps = traced(&database, BEGIN, false, database.begin()).await?;
    let link = Link {
        database: Arc::clone(&database),
        steps,
    };
    let mut running = RUNNING.try_with(Clone::clone).unwrap_or_default();
    running.push(link.clone());
    let mut transaction = Transaction { link };

    let result = RUNNING.scope(running, callback(&mut transaction)).await;
    let outcome = if result.is_ok() {
        Outcome::Commit
    } else {
        Outcome::Rollback
    };
    traced(&database, outcome.sql(), false, transaction.end(outcome)).await?;

    result
}

fn is_conflict<T>(result: &laravel::Result<T>) -> bool {
    let Err(error) = result else {
        return false;
    };

    matches!(error.downcast_ref::<Error>(), Some(Error::Conflict(_)))
}
