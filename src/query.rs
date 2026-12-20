//! [`Query`], which [`query!`](crate::query!) and [`QueryBuilder`](crate::QueryBuilder) build,
//! and the named connections it runs on.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use duckdb::types::Value;

use crate::append::{batch, flush_on, queue};
use crate::database::{Database, Lane};
use crate::manager::manager;
use crate::trace::{timed, traced};
use crate::transaction::{Link, Transaction, joined, transaction_on, transaction_with_attempts_on};
use crate::{Decode, DuckDbConfig, Encode, Error, FromRow, IntoRow, Param, Result, Row};

/// A query that [`query!`](crate::query!) or [`QueryBuilder`](crate::QueryBuilder) built. It runs
/// when one of its methods is awaited.
///
/// Reads (`select`, `select_one`, `select_as`, `select_one_as`, `scalar`) run on the quick
/// readers, or on the heavy readers after [`heavy`](Self::heavy). Writes (`execute`,
/// `statement`, `unprepared`) run one at a time on the writer.
///
/// Inside a [`transaction`](crate::transaction), every query runs in the transaction: one built
/// with the transaction, `duck::query!(tx, "...")`, borrows it until it runs, and the others on
/// the same connection join it.
///
/// Dropping the future of a running query, such as when the request that awaits it ends,
/// cancels the query in DuckDB.
#[must_use = "a query does nothing until one of its methods is awaited"]
pub struct Query<'t> {
    target: Target,
    sql: String,
    params: Vec<Param>,
    heavy: bool,
    empty_list: bool,
    transaction: PhantomData<&'t mut Transaction>,
}

/// Where a query runs.
enum Target {
    Default,
    Named(String),
    Transaction(Link),
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::Named(name) => f.write_str(name),
            Self::Transaction(_) => f.write_str("transaction"),
        }
    }
}

/// Shows the SQL but not the bound values, which may be secrets.
impl fmt::Debug for Query<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query")
            .field("connection", &self.target)
            .field("sql", &self.sql)
            .field("bindings", &self.params.len())
            .field("heavy", &self.heavy)
            .finish_non_exhaustive()
    }
}

impl Query<'static> {
    #[doc(hidden)]
    pub const fn __template() -> Self {
        Self::on(Target::Default)
    }

    pub(crate) const fn in_transaction(link: Link) -> Self {
        Self::on(Target::Transaction(link))
    }

    /// A query of the default connection with `sql` and its `?` parameters, built in the crate.
    pub(crate) fn from_parts(sql: String, params: Vec<Param>) -> Self {
        let mut query = Self::on(Target::Default);
        query.sql = sql;
        query.params = params;

        query
    }
}

impl Query<'_> {
    /// The query, failing when it runs if a list binding was empty.
    pub(crate) const fn failing_on_empty_list(mut self, empty_list: bool) -> Self {
        self.empty_list = empty_list;

        self
    }

    const fn on(target: Target) -> Self {
        Self {
            target,
            sql: String::new(),
            params: Vec::new(),
            heavy: false,
            empty_list: false,
            transaction: PhantomData,
        }
    }

    #[doc(hidden)]
    pub fn __bind(mut self, sql: &mut String, value: impl Encode) -> Self {
        sql.push('?');
        self.params.push(value.encode());

        self
    }

    #[doc(hidden)]
    pub fn __finish(mut self, sql: String, empty_list: bool) -> Self {
        self.sql = sql;
        self.empty_list = empty_list;

        self
    }

    /// Runs the read on the heavy readers, so a slow report never holds up the quick reads that
    /// pages and APIs wait for. Writes, and queries in a transaction, ignore it.
    pub const fn heavy(mut self) -> Self {
        self.heavy = true;

        self
    }

    /// Runs the query as a read and returns every row.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection can't be opened or the query fails.
    pub async fn select(self) -> Result<Vec<Row>> {
        self.fetch(None).await
    }

    /// Runs the query as a read and returns its first row, or `None` when it returns no rows.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection can't be opened or the query fails.
    pub async fn select_one(self) -> Result<Option<Row>> {
        Ok(self.fetch(Some(1)).await?.into_iter().next())
    }

    /// Runs the query as a read and maps every row into `T`.
    ///
    /// # Errors
    ///
    /// Returns the query's error, or the first row that doesn't map.
    pub async fn select_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.select().await?.iter().map(T::from_row).collect()
    }

    /// Runs the query as a read and maps its first row into `T`, or returns `None` when it
    /// returns no rows.
    ///
    /// # Errors
    ///
    /// Returns the query's error, or the row's mapping error.
    pub async fn select_one_as<T: FromRow>(self) -> Result<Option<T>> {
        self.select_one().await?.as_ref().map(T::from_row).transpose()
    }

    /// Runs the query as a read and returns its first row's only column, or `None` when it
    /// returns no rows. Read a column that can be NULL as `Option<T>`, so `Some(None)` is a NULL.
    ///
    /// # Errors
    ///
    /// Returns the query's error, or an error when the row has more than one column or its value
    /// doesn't read as `T`.
    pub async fn scalar<T: Decode>(self) -> Result<Option<T>> {
        self.select_one_as().await
    }

    /// Runs a write, such as `INSERT`, `UPDATE` or `DELETE`, and returns how many rows it
    /// changed. It runs after the rows [`append`](crate::append)ed before it are written.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection can't be opened or the statement fails;
    /// [`Error::Conflict`] when a transaction that hasn't committed changed the same rows.
    pub async fn execute(mut self) -> Result<u64> {
        let (sql, params) = self.prepared()?;
        self.run(Lane::Writer, false, sql, move |connection, sql| {
            let changed = connection.prepare(sql)?.execute(duckdb::params_from_iter(params))?;
            Ok(u64::try_from(changed).unwrap_or(u64::MAX))
        })
        .await
    }

    /// Runs a statement on the writer, such as `CREATE TABLE` or `CREATE VIEW`.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection can't be opened or the statement fails.
    pub async fn statement(self) -> Result<()> {
        self.execute().await?;

        Ok(())
    }

    /// Runs SQL on the writer without preparing it, such as several statements separated by
    /// semicolons. The query can't have bindings.
    ///
    /// # Errors
    ///
    /// Returns an error when the query has bindings, the connection can't be opened, or the SQL
    /// fails.
    pub async fn unprepared(mut self) -> Result<()> {
        if !self.params.is_empty() {
            return Err(Error::Query("unprepared SQL can't have bindings".to_owned()));
        }
        let sql = std::mem::take(&mut self.sql);
        self.run(Lane::Writer, false, sql, |connection, sql| {
            Ok(connection.execute_batch(sql)?)
        })
        .await
    }

    /// Runs `COPY (query) TO destination` on the heavy readers, or in the query's
    /// transaction, and returns how many rows it wrote.
    pub(crate) async fn copy_to(mut self, destination: String) -> Result<u64> {
        let (sql, params) = self.prepared()?;
        let sql = format!("COPY ({}) TO {destination}", sql.trim().trim_end_matches(';'));
        self.run(Lane::Heavy, false, sql, move |connection, sql| {
            let written = connection.prepare(sql)?.execute(duckdb::params_from_iter(params))?;
            Ok(u64::try_from(written).unwrap_or(u64::MAX))
        })
        .await
    }

    /// Reads at most `limit` rows, or every row.
    async fn fetch(mut self, limit: Option<usize>) -> Result<Vec<Row>> {
        let lane = if self.heavy { Lane::Heavy } else { Lane::Reader };
        let (sql, params) = self.prepared()?;
        self.run(lane, true, sql, move |connection, sql| {
            read_rows(connection, sql, params, limit)
        })
        .await
    }

    /// Takes the SQL and its values, or the error of a binding that can't run.
    fn prepared(&mut self) -> Result<(String, Vec<Value>)> {
        if self.empty_list {
            return Err(Error::Query(
                "an empty list can't bind: `IN ()` isn't SQL, so leave the condition out when the list is empty"
                    .to_owned(),
            ));
        }
        let params = std::mem::take(&mut self.params)
            .into_iter()
            .map(Param::into_value)
            .collect::<Result<_>>()?;

        Ok((std::mem::take(&mut self.sql), params))
    }

    /// Runs `work` with `sql` in the query's transaction, in the task's transaction on the same
    /// connection, or on `lane`, in a `db_query` span; `read` tells the listeners whether a read
    /// method ran it.
    async fn run<T: Send + 'static>(
        self,
        lane: Lane,
        read: bool,
        sql: String,
        work: impl FnOnce(&duckdb::Connection, &str) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (database, link) = match self.target {
            Target::Transaction(link) => (Arc::clone(link.database()), Some(link)),
            Target::Default => with_transaction(database(None).await?),
            Target::Named(name) => with_transaction(database(Some(&name)).await?),
        };
        let sql: Arc<str> = sql.into();
        let thread_sql = Arc::clone(&sql);
        let work = timed(move |connection| work(connection, &thread_sql));
        let run = async {
            match link {
                Some(link) => link.run(work).await,
                None => database.run(lane, work).await,
            }
        };

        traced(&database, &sql, read, run).await
    }
}

/// `database`, with the transaction the current task runs on it, if any.
fn with_transaction(database: Arc<Database>) -> (Arc<Database>, Option<Link>) {
    let link = joined(&database);

    (database, link)
}

/// The open database of the connection `name`, or of the default connection.
pub(crate) async fn database(name: Option<&str>) -> Result<Arc<Database>> {
    let manager = manager().await?;

    manager.database(name.unwrap_or(manager.default_connection())).await
}

pub(crate) fn read_rows(
    connection: &duckdb::Connection,
    sql: &str,
    params: Vec<Value>,
    limit: Option<usize>,
) -> Result<Vec<Row>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(duckdb::params_from_iter(params))?;
    let columns: Arc<[String]> = rows
        .as_ref()
        .map_or_else(Vec::new, duckdb::Statement::column_names)
        .into();
    let mut read = Vec::new();
    while let Some(row) = rows.next()? {
        let values = (0..columns.len())
            .map(|index| row.get::<_, Value>(index))
            .collect::<std::result::Result<_, _>>()?;
        read.push(Row::new(Arc::clone(&columns), values));
        if limit.is_some_and(|limit| read.len() >= limit) {
            break;
        }
    }

    Ok(read)
}

/// A named connection from [`DuckDbConfig`], for [`query!`](crate::query!):
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// # async fn count() -> duck::Result<Option<i64>> {
/// duck::query!(duck::connection("archive")?, "SELECT count(*) FROM events").scalar::<i64>().await
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    name: String,
}

impl Connection {
    /// The connection named `name`, which the caller knows is configured.
    pub(crate) fn named(name: &str) -> Self {
        Self { name: name.to_owned() }
    }

    /// The connection's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[doc(hidden)]
    pub fn __template(&self) -> Query<'static> {
        Query::on(Target::Named(self.name.clone()))
    }

    /// Queues `rows` for the table `table` on this connection, as [`append`](crate::append)
    /// does on the default one.
    ///
    /// # Errors
    ///
    /// As [`append`](crate::append).
    pub fn append<T: IntoRow>(
        &self,
        table: &str,
        rows: impl IntoIterator<Item = T>,
    ) -> impl Future<Output = Result<()>> + Send {
        queue(Some(self.name.clone()), batch(table, rows))
    }

    /// Waits until every row appended to this connection before it is written, as
    /// [`flush`](crate::flush) does on the default one.
    ///
    /// # Errors
    ///
    /// As [`flush`](crate::flush).
    pub async fn flush(&self) -> Result<()> {
        flush_on(Some(&self.name)).await
    }

    /// Runs `callback` in a transaction on this connection, as
    /// [`transaction`](crate::transaction) does on the default one.
    ///
    /// # Errors
    ///
    /// As [`transaction`](crate::transaction).
    pub async fn transaction<T, F>(&self, callback: F) -> laravel::Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T>,
    {
        transaction_on(Some(&self.name), callback).await
    }

    /// Runs `callback` in a transaction on this connection, and again on a conflict, as
    /// [`transaction_with_attempts`](crate::transaction_with_attempts) does on the default one.
    ///
    /// # Errors
    ///
    /// As [`transaction_with_attempts`](crate::transaction_with_attempts).
    pub async fn transaction_with_attempts<T, F>(&self, attempts: u32, callback: F) -> laravel::Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> laravel::Result<T> + Clone,
    {
        transaction_with_attempts_on(Some(&self.name), attempts, callback).await
    }
}

/// The connection named `name`. It opens on its first query.
///
/// # Errors
///
/// Returns [`Error::UnknownConnection`] when [`DuckDbConfig`] has no connection with this name.
///
/// # Panics
///
/// Panics outside the application, as `laravel::config()` does.
pub fn connection(name: &str) -> Result<Connection> {
    let config = laravel::config();
    let known = config
        .get::<DuckDbConfig>()
        .is_some_and(|config| config.connections.contains_key(name));
    if !known {
        return Err(Error::UnknownConnection(name.to_owned()));
    }

    Ok(Connection { name: name.to_owned() })
}
