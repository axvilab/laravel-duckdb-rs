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
- Migrations compiled into the binary, run forward in name order as the database opens, and
  `duckdb:migrate`, `duckdb:migrate:status`, `duckdb:migrate:fresh` and `make:duckdb-migration`
- Files and `:memory:` databases, and named connections

## Installation

```toml
[dependencies]
laravel-duckdb = "0.1"
```

DuckDB is compiled from source into your binary, so the first build takes a few minutes.

Add it in `src/app.rs`, with the migrations in `database/duckdb`:

```rust
use laravel_duckdb::RegistersDuckDb;

laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb");

Application::configure().duckdb(|duck| {
    duck.migrations(duck_migrations());
})
```

and watch that directory in `build.rs`, so a new migration rebuilds the application:

```rust
println!("cargo::rerun-if-changed=database/duckdb");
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

Application::configure().duckdb(|_| {}).with_config(|config, _| {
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

## Migrations

```shell
laravel make:duckdb-migration create_page_views_table
```

writes `database/duckdb/2026_12_18_120000_create_page_views_table.rs`, named by the current UTC
time so migrations run in the order they're made. Edit it:

```rust
use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(tx, "CREATE TABLE page_views (path VARCHAR NOT NULL, viewed_at TIMESTAMP NOT NULL)")
        .statement()
        .await?;

    Ok(())
}
```

The migration and its row in the `duckdb_migrations` table commit together; on an error, both
roll back. A `migrate(db: &duck::Connection)` runs without a transaction, for work that commits
in steps; it's recorded once it returns `Ok`, so write it to run again from the top. Migrations
only run forward: to undo one, add another.

They run on the default connection, by themselves: when the server opens the file as it starts,
and when any process opens it first, before its first query. Each run records its migrations
under one batch number. When one fails, the file doesn't open: queries return
`duck::Error::Migration` with its name and error, the migrations before it stay applied, and the
next open runs it again. The server tries again every minute.

The commands work on the file when no server holds it:

| Command | |
| --- | --- |
| `duckdb:migrate` | runs the pending migrations and lists them |
| `duckdb:migrate:status` | lists every migration, its batch and whether it ran, without running any |
| `duckdb:migrate:fresh` | drops every table, view, macro, sequence, type and schema, then runs every migration |
| `make:duckdb-migration` | writes a new migration; `--create=TABLE` or `--table=TABLE` names the table |

With `APP_ENV=production`, `duckdb:migrate` and `duckdb:migrate:fresh` ask first; `--force`
runs them without asking. While the server holds the file, they print `duck::Error::Locked`
with its PID: restarting the server runs the pending migrations.

A package registers its own migrations in its service provider. They run with the
application's, in name order, and two migrations with the same name stop the application from
starting:

```rust
use laravel_duckdb::DuckDbRegistrar;

laravel_duckdb::migrations!(fn migrations = "database/duckdb");

impl ServiceProvider for StatsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.duckdb().migrations(migrations());
    }
}
```

## Fast inserts

```rust
#[derive(duck::IntoRow)]
struct PageView {
    path: String,
    viewed_at: jiff::Timestamp,
}

duck::append("page_views", [PageView { path, viewed_at: jiff::Timestamp::now() }]).await?;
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
