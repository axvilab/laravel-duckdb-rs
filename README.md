# laravel-duckdb

[DuckDB](https://duckdb.org) for [Laravel Rust](https://crates.io/crates/laravel-rust): analytics
queries next to the application's own database, written the way `db::query!` is.

```rust
use laravel_duckdb as duck;

#[derive(duck::FromRow)]
struct Hits {
    path: String,
    hits: i64,
}

let hits = duck::query!("SELECT path, count(*) AS hits FROM events WHERE created_at > {since} GROUP BY path")
    .heavy()
    .select_as::<Hits>()
    .await?;
```

## Features

- `duck::query!` with `{value}` and `{...values}` bindings, and `select`, `select_one`,
  `select_as`, `select_one_as`, `scalar`, `execute`, `statement` and `unprepared`
- `#[derive(duck::FromRow)]` and `#[derive(duck::IntoRow)]` with `#[db(rename = "..")]` and
  `#[db(json)]`
- `duck::append` for fast inserts through DuckDB's appender, written in batches, and
  `duck::flush` to wait for them
- `duck::transaction` and `duck::transaction_with_attempts`, which runs again on a write-write
  conflict
- Integers, floats, `bool`, strings, bytes, `jiff` timestamps, dates, times and date-times,
  `uuid`, JSON
- A writer thread and two lanes of readers, so a slow report never holds up a quick read
- A query stops in DuckDB when its request goes away, or after `DUCKDB_QUERY_TIMEOUT`
- The server owns the file: it opens it as it starts, and writes the appended rows and
  checkpoints it as it stops; another process gets `duck::Error::Locked` with the server's PID
- Files and `:memory:` databases, and named connections

## Installation

```toml
[dependencies]
laravel-duckdb = "0.1"
```

DuckDB is compiled from source into your binary, so the first build takes a few minutes.

Add it in `src/app.rs`:

```rust
use laravel_duckdb::RegistersDuckDb;

Application::configure().duckdb()
```

and point it at a file in `.env`:

```ini
DUCKDB_PATH=storage/app/analytics.duckdb
```

| Variable | Default | |
| --- | --- | --- |
| `DUCKDB_PATH` | `storage/app/database.duckdb` | the file, or `:memory:` |
| `DUCKDB_READERS` | `4` | threads for quick reads |
| `DUCKDB_HEAVY_READERS` | `2` | threads for `.heavy()` reads |
| `DUCKDB_THREADS` | one per core | threads DuckDB may use for one query |
| `DUCKDB_MEMORY_LIMIT` | 80% of RAM | such as `4GB` |
| `DUCKDB_QUERY_TIMEOUT` | none | seconds a query may take |
| `DUCKDB_FLUSH_EVERY` | `1` | seconds an appended row may wait before it's written |
| `DUCKDB_FLUSH_ROWS` | `10000` | appended rows written at once, without waiting |
| `DUCKDB_QUEUE_ROWS` | `100000` | appended rows that may wait for the writer |

More files are named connections:

```rust
use laravel_duckdb::{ConnectionConfig, DuckDbConfig};

Application::configure().duckdb().with_config(|config, _| {
    config
        .section_mut::<DuckDbConfig>()
        .add_connection("archive", ConnectionConfig::file("storage/app/archive.duckdb"));
})
```

```rust
let count = duck::query!(duck::connection("archive")?, "SELECT count(*) FROM events")
    .scalar::<i64>()
    .await?;
```

## Fast inserts

```rust
#[derive(duck::IntoRow)]
struct PageView {
    path: String,
    at: jiff::Timestamp,
}

duck::append("page_views", [PageView { path, at: jiff::Timestamp::now() }]).await?;
```

`duck::append` queues the rows and returns; it doesn't wait for the disk. The writer writes them
in batches through DuckDB's appender every `DUCKDB_FLUSH_EVERY`, or as soon as
`DUCKDB_FLUSH_ROWS` rows wait. Reads see them once they're written; `duck::flush().await` waits
until everything appended before it is. A write query or a transaction writes them first.

When the writer falls behind and `DUCKDB_QUEUE_ROWS` rows wait, `duck::append` fails with
`duck::Error::QueueFull` and queues none of the batch, so a request never waits on the queue.
A row DuckDB refuses, such as one for a missing table, is logged, and the next `duck::flush`
returns the error.

On a crash, the rows not written yet are lost: at most `DUCKDB_FLUSH_EVERY` of them, plus the
queue. When the server stops, it writes them all and checkpoints, within its
`SERVER_SHUTDOWN_TIMEOUT`; what's still queued after that is dropped and logged.

## Transactions

```rust
duck::transaction(async |tx| {
    duck::query!(tx, "DELETE FROM daily_totals WHERE day = {day}").execute().await?;
    duck::query!(tx, "INSERT INTO daily_totals SELECT {day}, count(*) FROM page_views").execute().await?;
    Ok(())
})
.await?;
```

The transaction commits when the callback returns `Ok`, rolls back on an error, and returns the
callback's value. It runs on the writer, so other writes wait for it while reads go on. Queries
inside that don't take `tx` join it. DuckDB has no savepoints, so a transaction inside another
on the same connection fails with `duck::Error::NestedTransaction`.

`duck::transaction_with_attempts(3, async |tx| ..)` runs the callback again when DuckDB refuses a
change with `duck::Error::Conflict`, because another transaction changed the same rows.

## One process owns the file

DuckDB lets one process at a time open a database file. Here that process is the server. A queue
worker or a command that opens the file while the server runs gets `duck::Error::Locked`, with
the server's PID, in a few milliseconds. `duck::is_owner()` tells a command whether it may work
on the file itself, and `duck::close()` checkpoints and closes the file when such a command is
done.

## License

MIT or Apache-2.0, at your choice.
