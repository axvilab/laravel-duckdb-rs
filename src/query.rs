//! [`Query`], which [`query!`](crate::query!) builds, and the named connections it runs on.

use std::fmt;
use std::sync::Arc;

use duckdb::types::Value;

use crate::database::Lane;
use crate::manager::manager;
use crate::value::Encoded;
use crate::{Decode, DuckDbConfig, Encode, Error, FromRow, Param, Result, Row};

/// A query that [`query!`](crate::query!) built. It runs when one of its methods is awaited.
///
/// Reads (`select`, `select_one`, `select_as`, `select_one_as`, `scalar`) run on the quick
/// readers, or on the heavy readers after [`heavy`](Self::heavy). Writes (`execute`,
/// `statement`, `unprepared`) run one at a time on the writer.
///
/// Dropping the future of a running query, such as when the request that awaits it ends,
/// cancels the query in DuckDB.
#[must_use = "a query does nothing until one of its methods is awaited"]
pub struct Query {
    connection: Option<String>,
    sql: String,
    params: Vec<Param>,
    heavy: bool,
    empty_list: bool,
}

/// Shows the SQL but not the bound values, which may be secrets.
impl fmt::Debug for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query")
            .field("connection", &self.connection)
            .field("sql", &self.sql)
            .field("bindings", &self.params.len())
            .field("heavy", &self.heavy)
            .finish_non_exhaustive()
    }
}

impl Query {
    #[doc(hidden)]
    pub const fn __template() -> Self {
        Self::on(None)
    }

    const fn on(connection: Option<String>) -> Self {
        Self {
            connection,
            sql: String::new(),
            params: Vec::new(),
            heavy: false,
            empty_list: false,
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
    /// pages and APIs wait for. Writes ignore it.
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
    /// changed.
    ///
    /// # Errors
    ///
    /// Returns an error when the connection can't be opened or the statement fails.
    pub async fn execute(self) -> Result<u64> {
        let (sql, params) = self.prepared()?;
        self.run(Lane::Writer, move |connection| {
            let changed = connection.prepare(&sql)?.execute(duckdb::params_from_iter(params))?;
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
    pub async fn unprepared(self) -> Result<()> {
        if !self.params.is_empty() {
            return Err(Error::Query("unprepared SQL can't have bindings".to_owned()));
        }
        let sql = self.sql.clone();
        self.run(Lane::Writer, move |connection| Ok(connection.execute_batch(&sql)?))
            .await
    }

    /// Reads at most `limit` rows, or every row.
    async fn fetch(self, limit: Option<usize>) -> Result<Vec<Row>> {
        let lane = if self.heavy { Lane::Heavy } else { Lane::Reader };
        let (sql, params) = self.prepared()?;
        self.run(lane, move |connection| read_rows(connection, &sql, params, limit))
            .await
    }

    /// The SQL and its values, or the error of a binding that can't run.
    fn prepared(&self) -> Result<(String, Vec<Value>)> {
        if self.empty_list {
            return Err(Error::Query("`{...values}` expanded an empty list".to_owned()));
        }
        let params = self
            .params
            .iter()
            .map(|param| match &param.0 {
                Encoded::Value(value) => Ok(value.clone()),
                Encoded::Invalid(message) => Err(Error::Query(message.clone())),
            })
            .collect::<Result<_>>()?;

        Ok((self.sql.clone(), params))
    }

    async fn run<T: Send + 'static>(
        &self,
        lane: Lane,
        work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let manager = manager().await?;
        let name = self.connection.as_deref().unwrap_or(manager.default_connection());

        manager.database(name).await?.run(lane, work).await
    }
}

fn read_rows(connection: &duckdb::Connection, sql: &str, params: Vec<Value>, limit: Option<usize>) -> Result<Vec<Row>> {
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
    /// The connection's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[doc(hidden)]
    pub fn __template(&self) -> Query {
        Query::on(Some(self.name.clone()))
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
