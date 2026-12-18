---
title: Rust functions in SQL
summary: Register a Rust function or closure that DuckDB's SQL calls by name, on every connection, with typed arguments and results.
order: 10
---

# Rust functions in SQL

When SQL can't say it, or the application already has the Rust for it, register the Rust as a
SQL function. It's registered on the DuckDB builder, and every connection has it, the readers'
and the writer's, from the moment its database opens:

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure().duckdb(|duck| {
        duck.migrations(duck_migrations())
            .function("slugify", slugify)
            .function("is_bot", |agent: &str| agent.to_lowercase().contains("bot"))
            .function("status_class", |status: i32| format!("{}xx", status / 100))
            .function("parse_version", |text: &str| {
                text.trim_start_matches('v').parse::<i64>()
            })
            .volatile_function("next_number", next_number);
    })
}
```

with a function of the application:

```rust
pub fn slugify(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}
```

SQL calls it by its name, as it calls its own functions:

```rust
pub async fn views_by_status_class() -> duck::Result<Vec<(String, i64)>> {
    let rows = duck::query!(
        "SELECT status_class(status) AS class, count(*) AS views FROM page_views GROUP BY class ORDER BY class"
    )
    .select()
    .await?;

    rows.iter()
        .map(|row| Ok((row.try_get("class")?, row.try_get("views")?)))
        .collect()
}
```

A package registers its functions the same way, on `app.duckdb()` in its service provider; see
[Migrations of a package](migrations.md#migrations-of-a-package).

## Types

A function takes up to four arguments and returns one value. The Rust types name the SQL types:

| Rust | SQL |
| --- | --- |
| `bool` | `BOOLEAN` |
| `i32` | `INTEGER` |
| `i64` | `BIGINT` |
| `f64` | `DOUBLE` |
| `&str`, `String` | `VARCHAR`; `&str` as an argument only |
| `laravel::time::Timestamp` | `TIMESTAMP` |

DuckDB casts the arguments to these where it can, such as a `SMALLINT` column into an `i64`, and
says so when it can't, before the query runs.

| It returns | SQL gets |
| --- | --- |
| a value | the value |
| `Option<T>` | NULL for `None` |
| `Result<T, E>` | the value, or for `Err` a failed query with the error's message |

A row whose argument is NULL is NULL without a call, so the function never sees a NULL. A
function that panics fails its query, as an `Err` does, and the connection goes on.

## Volatile functions

DuckDB may call a function once for the same arguments, such as once for a constant. A function
that returns something else each time, such as a counter, registers with `volatile_function`, so
it runs for every row:

```rust
static NEXT: AtomicI64 = AtomicI64::new(1);

pub fn next_number() -> i64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}
```

## Where it runs

DuckDB calls the function on its own threads, with many rows at a time, so it's `Send + Sync`
and doesn't block: it runs inside the query, and a slow function makes a slow query. It can't
await, and can't query DuckDB itself.

## Errors you may meet

- `duck::Error::Query` with ``can't name a DuckDB function``: the name is letters, digits and
  underscores, not starting with a digit. The database doesn't open.
- `duck::Error::Query` with ``the DuckDB function `slugify` is registered twice``: two
  registrations have one name. The database doesn't open.
- `duck::Error::Query` from DuckDB, such as ``No function matches the given name and argument
  types``: the SQL passes arguments that don't cast to the function's types.
- `duck::Error::Query` with the message of the function's `Err` or panic.
