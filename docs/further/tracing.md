---
title: Tracing
summary: Each DuckDB query runs in the framework's db_query span, and duck::listen hears each one that succeeds.
order: 2
---

# Tracing

DuckDB queries show in the application's traces the way its own database queries do, and
`duck::listen` hears each one, such as to log the slow ones.

## Spans

Each query runs in a `db_query` span with the fields of Laravel Rust's own, so OpenTelemetry and
Sentry show DuckDB next to PostgreSQL:

| Field | Value |
| --- | --- |
| `db.system.name` | `duckdb` |
| `db.operation.name` | the statement, such as `SELECT` |
| `db.collection.name` | the table, when one stands out, such as `page_views` |
| `db.query.text` | the SQL with every literal replaced by `?`, and no bound values |
| `otel.name` | the operation and table, such as `SELECT page_views` |
| `otel.status_code` | `error` when the query failed |

That's the SQL of `duck::query!`, of `duck::export`, and the `BEGIN TRANSACTION`, `COMMIT` and
`ROLLBACK` of transactions. The framework treats them as its own: they stay out of its log lines,
and go out with its traces when OpenTelemetry is on.

## Listen to queries

`duck::listen` calls a function after each query that succeeds, on every DuckDB connection of the
application, in the shape of `db::listen`. Register it as the application boots:

```rust
pub struct SlowQueriesServiceProvider;

impl ServiceProvider for SlowQueriesServiceProvider {
    async fn boot(&self, _: &Container) -> laravel::Result<()> {
        duck::listen(|query| {
            if query.elapsed.as_millis() > 500 {
                tracing::warn!(connection = %query.connection, sql = %query.sql, "a slow DuckDB query");
            }
        });

        Ok(())
    }
}
```

| `duck::QueryInfo` | |
| --- | --- |
| `connection` | the connection's name, such as `default` |
| `sql` | the SQL as sent, with `?` for each bound value and without the values |
| `read` | whether a read method, such as `select`, ran it |
| `elapsed` | how long DuckDB took, not counting the wait for its thread |

The function runs on the task that awaited the query, so keep it quick. It hears the queries of
`duck::query!`, `duck::export` and transactions' `BEGIN`, `COMMIT` and `ROLLBACK`; appended rows,
the migrations' own records, retention and compaction aren't queries it hears.

## Errors you may meet

- `` `duck::listen` needs `.duckdb(..)` on the application's builder `` as a panic: the
  application doesn't register DuckDB.
