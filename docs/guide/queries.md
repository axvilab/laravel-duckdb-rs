---
title: Queries and types
summary: Write DuckDB queries with duck::query!, bind values, read rows into structs, and pick the threads a query runs on.
order: 1
---

# Queries and types

`duck::query!` builds a query from SQL, in the shape of Laravel Rust's `db::query!`; one of its
methods runs it. The examples import the crate as `duck`:

```rust
use laravel_duckdb as duck;
```

## Bind values

`{name}` binds the variable `name` in scope, and `{name.field}` one of its fields, always as a
value, never as SQL text, so a value can't change the query. `{...names}` binds each item of a
collection, separated by commas. `{{` and `}}` write literal braces, as in DuckDB's struct
literals:

```rust
let one = duck::query!("SELECT * FROM page_views WHERE path = {path}").select().await?;
let many = duck::query!("SELECT * FROM page_views WHERE path IN ({...paths})").select().await?;
let failed = duck::query!("SELECT * FROM page_views WHERE status = {filter.status}").select().await?;
let structs = duck::query!("SELECT {{'path': path}} AS item FROM page_views").select().await?;
```

A binding can't stand inside quotes or a comment, and `?` or `$1` parameters are refused: the
macro says so as the code compiles. An empty list for `{...paths}` fails when the query runs.

## Run it

| Method | Runs on | Returns |
| --- | --- | --- |
| `select()` | readers | every row, as `Vec<duck::Row>` |
| `select_one()` | readers | the first row, or `None` |
| `select_as::<T>()` | readers | every row mapped into `T` |
| `select_one_as::<T>()` | readers | the first row mapped into `T`, or `None` |
| `scalar::<T>()` | readers | the first row's only column, or `None` without rows |
| `execute()` | writer | how many rows changed |
| `statement()` | writer | nothing, for `CREATE`, `ALTER` and the like |
| `unprepared()` | writer | nothing; runs several statements separated by semicolons, without bindings |

```rust
let deleted = duck::query!("DELETE FROM page_views WHERE status = 404").execute().await?;
duck::query!("CREATE OR REPLACE VIEW errors AS SELECT * FROM page_views WHERE status >= 500")
    .statement()
    .await?;
duck::query!(
    "CREATE SCHEMA IF NOT EXISTS reports;
     CREATE TABLE IF NOT EXISTS reports.weekly (week DATE, views BIGINT);"
)
.unprepared()
.await?;
```

## Read rows into a struct

`#[derive(duck::FromRow)]` reads each field from the column of the same name.
`#[db(rename = "column")]` reads another column, and `#[db(json)]` reads a JSON column into any
type serde deserializes. An `Option` field reads NULL as `None`. Extra columns are ignored, and a
missing column is an error:

```rust
#[derive(duck::FromRow)]
pub struct PathStats {
    pub path: String,
    #[db(rename = "views")]
    pub count: i64,
    pub last_status: Option<i32>,
    #[db(json)]
    pub statuses: Vec<i32>,
}

pub async fn path_stats() -> duck::Result<Vec<PathStats>> {
    duck::query!(
        "SELECT path, count(*) AS views, max(status) AS last_status,
                to_json(list(DISTINCT status ORDER BY status)) AS statuses
         FROM page_views GROUP BY path ORDER BY path"
    )
    .select_as::<PathStats>()
    .await
}
```

Without a struct, read a `duck::Row` by column name or position:

```rust
let row = duck::query!("SELECT path, count(*) AS views FROM page_views GROUP BY path LIMIT 1")
    .select_one()
    .await?;
let Some(row) = row else {
    return Ok(None);
};
let path: String = row.try_get("path")?;
let views: i64 = row.try_get(1)?;
```

A single value comes with `scalar`. A column that can be NULL reads as `Option<T>`, so
`Some(None)` is a row whose value is NULL:

```rust
let total = duck::query!("SELECT count(*) FROM page_views").scalar::<i64>().await?;
let latest = duck::query!("SELECT max(viewed_at) FROM page_views")
    .scalar::<Option<Timestamp>>()
    .await?;
```

## Types

| Rust | DuckDB |
| --- | --- |
| `bool` | `BOOLEAN` |
| `i8`, `i16`, `i32`, `i64`, `i128`, `u8`, `u16`, `u32`, `u64` | the integer types; a value converts between widths when it fits |
| `f32`, `f64` | `FLOAT`, `DOUBLE`; `DECIMAL` reads as a float |
| `String`, `&str` | `VARCHAR`; an `ENUM` reads as text |
| `Vec<u8>`, `&[u8]` | `BLOB` |
| `laravel::time::Timestamp` | `TIMESTAMP`, in UTC |
| `laravel::time::civil::DateTime` | `TIMESTAMP`, its wall clock read as UTC |
| `laravel::time::civil::Date`, `laravel::time::civil::Time` | `DATE`, `TIME` |
| `laravel::time::Span` | `INTERVAL`, such as `5.minutes()`; see [Time series](time-series.md#intervals) |
| `laravel::time::SignedDuration`, `std::time::Duration` | `INTERVAL` without months; `Duration` binds only |
| `uuid::Uuid` | `UUID`, or text |
| `serde_json::Value`, `duck::Json<T>` | `JSON`, or text that holds JSON |
| `Option<T>` | NULL as `None` |

Lists, structs and maps don't read into Rust types: turn them into JSON in SQL with
`to_json(..)` and read it with `#[db(json)]` or `duck::Json<T>`, as `PathStats` does.

A type of your own binds and reads as one of these, with `Encode` and `Decode`:

```rust
pub struct Path(pub String);

impl Encode for Path {
    fn encode(&self) -> Param {
        self.0.encode()
    }
}

impl Decode for Path {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        String::decode(row, index).map(Path)
    }
}
```

with `use laravel_duckdb::{Decode, Encode, Param, Result, Row};`.

## Quick reads and heavy reads

Reads run on threads of their own, apart from writes. There are two lanes of readers: quick reads
run on `DUCKDB_READERS` threads, 4 by default, and reads marked `.heavy()` on
`DUCKDB_HEAVY_READERS` threads, 2 by default. A slow report on the heavy lane never holds up the
quick reads a page waits for. Writes run one at a time on the writer thread, after the rows
appended before them.

`DUCKDB_THREADS` caps the threads DuckDB uses inside one query, one per core by default, and
`DUCKDB_MEMORY_LIMIT` its memory, such as `4GB`.

## Cancel and time out

When the request that awaits a query goes away, the query stops in DuckDB, so a closed browser tab
doesn't leave a report running. `DUCKDB_QUERY_TIMEOUT=30` stops any query that hasn't finished
30 seconds after it was sent, waiting included, with `duck::Error::Timeout`.

## Other connections

A named connection is another DuckDB database, configured in [Settings](../reference/settings.md#more-connections).
A first argument to `duck::query!` picks it:

```rust
let archived = duck::query!(duck::connection("archive")?, "SELECT count(*) FROM page_views")
    .scalar::<i64>()
    .await?;
```

## Errors you may meet

- `duck::Error::Decode`: ``the DuckDB column `views` can't be read: a VARCHAR doesn't read as i64``.
- `duck::Error::Query`: DuckDB refused the SQL, with its message.
- `duck::Error::Timeout` and `duck::Error::Cancelled`: the query ran out of time or was stopped.
- ``duck::Error::UnknownConnection``: ``there's no DuckDB connection named `archive` ``.
- ``duck::Error::PathNotAllowed``: the SQL reads a file outside the allowed directories;
  [Security](../further/security.md) explains.

[Errors](../reference/errors.md) lists them all.
