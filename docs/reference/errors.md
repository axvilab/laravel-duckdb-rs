---
title: Errors
summary: Every variant of duck::Error, what it means and what to do.
order: 3
---

# Errors

`duck::Error` is what laravel-duckdb returns; `duck::Result<T>` is `Result<T, duck::Error>`. It
converts into `laravel::Error` with `?`, as a `500`, and its variants can be matched:

```rust
match duck::query!("SELECT count(*) FROM page_views").scalar::<i64>().await {
    Ok(views) => Ok(views.unwrap_or(0)),
    Err(duck::Error::Locked { pid, .. }) => {
        Err(laravel::Error::msg(format!("the server ({pid:?}) holds the file")))
    }
    Err(error) => Err(error.into()),
}
```

| Variant | Means | What to do |
| --- | --- | --- |
| `Locked { pid, path }` | another process holds the file; `pid` when DuckDB names it | run the work in the server; see [One process owns the file](../guide/one-process.md) |
| `Timeout(Duration)` | a query didn't finish within `DUCKDB_QUERY_TIMEOUT`, or closing within `SERVER_SHUTDOWN_TIMEOUT` | make the query faster, run it on the heavy lane, or raise the limit |
| `Cancelled` | the query was stopped while it ran, such as when the connection closed | |
| `Closed` | the connection is closed: the application is stopping, or `duck::close()` ran | |
| `Conflict(message)` | another transaction changed the same rows and hasn't committed | `duck::transaction_with_attempts` |
| `NestedTransaction` | a transaction started inside another on the same connection | do the work in the outer transaction |
| `QueueFull { capacity }` | the append queue holds `DUCKDB_QUEUE_ROWS` rows; none of the batch was queued | drop the rows or try later; raise the limit |
| `Migration { name, message }` | a migration failed, so the file didn't open | fix the migration; the next open runs it again |
| `DuplicateMigrations(names)` | two migrations have the same name; the application doesn't start | rename one |
| `UnknownConnection(name)` | no connection has this name | add it with `DuckDbConfig::add_connection` |
| `ExtensionNotInstalled(Extension)` | the extension isn't installed, so the file didn't open | `duckdb:extensions:install` |
| `ExtensionNotEnabled(Extension)` | the work needs an extension the connection doesn't load | add it to `DUCKDB_EXTENSIONS` |
| `UnknownSearchIndex(table)` | `duck::search` or a rebuild names a table without a search index | register one with `duck.search_index(..)` |
| `SearchIndex { table, message }` | a search index can't be built, so the file didn't open; from a rebuild, the old index stays | the message says why; see [Full-text search](../guide/search.md#errors-you-may-meet) |
| `AppDatabase(message)` | the application's database can't be attached | the message says why |
| `PathNotAllowed(path)` | a file outside the allowed directories | `DuckDbConfig::allow_directory` |
| `Decode { column, message }` | a column is missing, or its value doesn't read as the type asked for | fix the query or the field's type |
| `ColumnNotAllowed(name)` | `QueryBuilder::push_column` was given a column that isn't in its list, or isn't a plain column name | check the name against the columns the query allows; answer the request with an error |
| `Query(message)` | DuckDB refused the query or the connection, with its message | |

`duck::Error` is `#[non_exhaustive]`: a `match` needs a last arm for the rest.

A query's error message comes from DuckDB, and may quote a value, such as the duplicate key of a
`Constraint Error`. The password of the application's database is never in an error.
