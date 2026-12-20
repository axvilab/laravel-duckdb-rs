//! [`QueryBuilder`]: a [`Query`] put together at run time, such as with optional filters and a
//! sort column a request picks.

use std::fmt;

use crate::sql::{identifier, is_identifier};
use crate::{Encode, Error, Param, Query, Result};

/// A [`Query`] put together piece by piece at run time, for the queries
/// [`query!`](crate::query!) can't write as one literal: conditions that are there only when a
/// filter is set, or a sort column the request picks.
///
/// ```
/// use laravel_duckdb as duck;
///
/// fn views(status: Option<i32>, sort: &str) -> duck::Result<duck::Query<'static>> {
///     let mut query = duck::QueryBuilder::new("SELECT path, status FROM page_views WHERE true");
///     if let Some(status) = status {
///         query.push(" AND status = ").push_bind(status);
///     }
///     query.push(" ORDER BY ").push_column(sort, &["path", "status"])?;
///
///     Ok(query.build())
/// }
///
/// assert!(views(Some(500), "status").is_ok());
/// assert!(matches!(views(None, "path; DROP TABLE page_views"), Err(duck::Error::ColumnNotAllowed(_))));
/// ```
///
/// [`build`](Self::build) returns the [`Query`], so it runs with the same methods as one
/// `query!` builds, on the default connection, in the task's transaction when there's one.
///
/// **Only SQL text written in the code goes through [`push`](Self::push).** A value from a request,
/// a form or the database goes through [`push_bind`](Self::push_bind), which binds it as a
/// parameter, and a column name from one through [`push_column`](Self::push_column), which takes
/// only the names the code allows. Text pushed with `push` becomes part of the SQL as it is.
#[must_use = "a query builder does nothing until it's built and run"]
pub struct QueryBuilder {
    sql: String,
    params: Vec<Param>,
    empty_list: bool,
}

/// Shows the SQL but not the bound values, which may be secrets.
impl fmt::Debug for QueryBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueryBuilder")
            .field("sql", &self.sql)
            .field("bindings", &self.params.len())
            .finish_non_exhaustive()
    }
}

impl QueryBuilder {
    /// Starts a query with `sql`, SQL text written in the code.
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            params: Vec::new(),
            empty_list: false,
        }
    }

    /// Appends `sql`, SQL text written in the code, as it is. Never pass it a value from a request
    /// or the database: bind those with [`push_bind`](Self::push_bind). Don't write `?` or `$1`
    /// parameters in it either; `push_bind` places them.
    pub fn push(&mut self, sql: &str) -> &mut Self {
        self.sql.push_str(sql);

        self
    }

    /// Appends a parameter and binds `value` to it, as `{value}` does in
    /// [`query!`](crate::query!), with the same types: a value can't change the query.
    pub fn push_bind(&mut self, value: impl Encode) -> &mut Self {
        self.sql.push('?');
        self.params.push(value.encode());

        self
    }

    /// Appends a parameter for each item of `values`, separated by commas, as `{...values}` does
    /// in [`query!`](crate::query!), such as inside `IN (...)`.
    ///
    /// `IN ()` isn't SQL, so the query fails when it runs if `values` is empty: leave the
    /// condition out when there's nothing to match.
    pub fn push_bind_list<T: Encode>(&mut self, values: impl IntoIterator<Item = T>) -> &mut Self {
        let mut first = true;
        for value in values {
            if !first {
                self.sql.push_str(", ");
            }
            first = false;
            self.push_bind(value);
        }
        self.empty_list |= first;

        self
    }

    /// Appends the column `name`, quoted, when it's one of `allowed`, such as a sort column a
    /// request picks. `allowed` is the fixed list of columns the code allows, written in the code.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ColumnNotAllowed`], and appends nothing, when `name` isn't in `allowed`,
    /// or isn't a plain column name of letters, digits and underscores that doesn't start with a
    /// digit.
    pub fn push_column(&mut self, name: &str, allowed: &[&str]) -> Result<&mut Self> {
        if !is_identifier(name) || !allowed.contains(&name) {
            return Err(Error::ColumnNotAllowed(name.to_owned()));
        }
        self.sql.push_str(&identifier(name));

        Ok(self)
    }

    /// The query, ready to run on the default connection.
    pub fn build(self) -> Query<'static> {
        Query::from_parts(self.sql, self.params).failing_on_empty_list(self.empty_list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_bind_as_parameters_and_never_as_text() {
        let mut query = QueryBuilder::new("SELECT * FROM t WHERE true");
        query.push(" AND path = ").push_bind("'; DROP TABLE t; --");
        query.push(" AND id IN (").push_bind_list([1_i64, 2, 3]).push(")");

        assert_eq!(query.sql, "SELECT * FROM t WHERE true AND path = ? AND id IN (?, ?, ?)");
        assert_eq!(query.params.len(), 4);
        assert!(!query.empty_list);
    }

    #[test]
    fn an_empty_list_is_remembered_so_the_query_fails() {
        let mut query = QueryBuilder::new("SELECT 1 WHERE 1 IN (");
        query.push_bind_list(Vec::<i64>::new()).push(")");

        assert!(query.empty_list);
        assert!(query.params.is_empty());
    }

    #[test]
    fn only_allowed_plain_columns_are_appended_quoted() {
        let allowed = ["duration_ms", "started_at", "path; DROP TABLE t", "1st"];
        let mut query = QueryBuilder::new("SELECT * FROM t ORDER BY ");
        query.push_column("duration_ms", &allowed).unwrap();

        for refused in [
            "status",
            "Duration_ms",
            "path; DROP TABLE t",
            "1st",
            "",
            "\"duration_ms\"",
            "t.duration_ms",
            "duration_ms DESC",
        ] {
            assert_eq!(
                query.push_column(refused, &allowed).unwrap_err(),
                Error::ColumnNotAllowed(refused.to_owned())
            );
        }
        assert_eq!(query.sql, "SELECT * FROM t ORDER BY \"duration_ms\"");
    }

    #[test]
    fn debug_shows_the_sql_but_not_the_values() {
        let mut query = QueryBuilder::new("SELECT 1 WHERE ");
        query.push("secret = ").push_bind("hunter2");

        let shown = format!("{query:?}");

        assert!(shown.contains("secret = ?"), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
