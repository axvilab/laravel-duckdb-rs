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
- Retention rules that delete old rows in the server, and compaction that gives their space back
- The application's own PostgreSQL, SQLite or MySQL database attached as `app`, read-only, and
  `duckdb:archive` to move a table's old rows from it into Parquet files by month
- `duck::export` into Parquet, CSV or JSON files, inside the directories the config allows
- `duckdb:status`, `duckdb:summarize`, `duckdb:compact` and `duckdb:extensions:install`
- Extensions only when the config names them, installed ahead of time: DuckDB never downloads one
  by itself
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
| `DUCKDB_EXTENSIONS` | none | extensions to load, such as `postgres,icu` |
| `DUCKDB_EXTENSION_DIRECTORY` | `~/.duckdb/extensions` | where extensions are installed |
| `DUCKDB_ATTACH_APP_DATABASE` | `false` | attach the application's database as the file opens |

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
next open runs it again. The server tries again every minute, and logs the same failure once an
hour.

A migration's queries reach the database that's opening because they run in the migration's
own task. A task it starts with `tokio::spawn` runs outside it: a DuckDB query there waits for the
open, which waits for the migration, so the migration never ends. Await the queries in the
migration itself.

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

## Retention and compaction

```rust
use laravel::time::ToSpan;
use laravel_duckdb::Retention;

Application::configure().duckdb(|duck| {
    duck.migrations(duck_migrations())
        .retention(Retention::table("page_views").column("viewed_at").keep(30.days()))
        .retention(Retention::table("events").keep(7.days()).every(10.minutes()))
        .compaction(1.week());
})
```

A retention rule deletes the rows of the default connection's table whose column, `created_at`
unless `.column(..)` names another, is older than `keep`, and checkpoints. It runs in the server
once an hour, or every `.every(..)`. Rows with a NULL time stay. A failing rule is logged and
doesn't stop the others.

Deleted rows leave space in the file that new rows reuse, but the file doesn't shrink.
Compaction copies the file into a new one without that space, then renames it over the old one,
so a crash leaves one or the other. `.compaction(1.week())` does it in the server once the file
is a week old (a compaction makes a new file), and `duckdb:compact` does it by hand when no
server holds the file. While it copies, writes wait and running queries are cancelled.

Both run in the server, which owns the file. A scheduled command couldn't open it.

## The application's database

DuckDB reads the application's own database through an extension: enable the feature for its
driver, and the extension on the connection:

```toml
laravel-duckdb = { version = "0.1", features = ["postgres"] } # or "sqlite", "mysql"
```

```ini
DUCKDB_EXTENSIONS=postgres
```

Install the extension once, such as at deploy, where the server can read it:

```shell
laravel duckdb:extensions:install
```

Then attach the default connection of the application's `database` config (`DATABASE_URL`) as
`app`, and query its tables next to DuckDB's:

```rust
duck::attach_app_database().await?;

let rows = duck::query!(
    "SELECT o.status, count(*) AS orders, count(v.path) AS views
     FROM app.orders o LEFT JOIN page_views v ON v.order_id = o.id
     GROUP BY o.status"
)
.heavy()
.select()
.await?;
```

`DUCKDB_ATTACH_APP_DATABASE=true`, or `ConnectionConfig::attach_app_database()`, attaches it as
the file opens. It's attached read-only. The credentials go into a DuckDB secret that lives in
memory: they're not in `duckdb_databases()`, the logs or the errors.

DuckDB never downloads an extension by itself. One the config names that isn't installed stops the
file from opening with `duck::Error::ExtensionNotInstalled`, and one it doesn't name fails with
`duck::Error::ExtensionNotEnabled`, both saying what to do. `Extension` lists the ones it knows:
`Postgres`, `Sqlite`, `MySql`, `Icu` and `Httpfs`.

## Exports and archives

```rust
use laravel_duckdb::Format;

let rows = duck::export(
    duck::query!("SELECT * FROM page_views WHERE viewed_at >= {since}"),
    "storage/app/exports/page-views.parquet",
    Format::Parquet,
)
.await?;
```

writes Parquet compressed with zstd, CSV with a header, or JSON with one object per line. The
file must be inside `storage/app/exports`, or a directory added with
`DuckDbConfig::allow_directory`, after symbolic links are followed.

`duckdb:archive` moves a table's old rows out of the application's database into Parquet files,
one directory per year and month:

```shell
laravel duckdb:archive orders --older-than 1y --dry-run
laravel duckdb:archive orders --older-than 1y
laravel duckdb:archive audits --older-than 90d --column logged_at --to storage/cold
```

In one transaction, it writes the rows older than the age, by `created_at` unless `--column`
names another, into `storage/archive/orders/year=2025/month=3/...`, reads the files back to check
they hold every row, and deletes the rows. When a count differs, it rolls back and removes the
files it wrote. `--dry-run` only counts. With `APP_ENV=production` it asks first; `--force` doesn't.
It works on the application's database only, so it runs while the server holds the DuckDB file.

The archive is plain Parquet, so DuckDB reads it back with SQL, by a path from the directory the
process runs in:

```rust
let rows = duck::query!(
    "SELECT year, month, sum(total) AS total
     FROM read_parquet('storage/archive/orders/**/*.parquet', hive_partitioning = true)
     GROUP BY ALL ORDER BY ALL"
)
.heavy()
.select()
.await?;
```

## Commands

| Command | |
| --- | --- |
| `duckdb:status` | the DuckDB version, the file and its write-ahead log, each table's rows, the pending migrations and the append queue |
| `duckdb:summarize TABLE` | DuckDB's `SUMMARIZE` of a table, or of a query that starts with `SELECT`, `FROM` or `WITH`, as a table |
| `duckdb:compact` | compacts the file |
| `duckdb:extensions:install` | downloads the extensions the connections load |
| `duckdb:archive TABLE --older-than AGE` | moves old rows of the application's database into Parquet files |

`--connection=NAME` picks another connection for the first three. While the server holds the
file, the commands that open it print `duck::Error::Locked` with the server's PID.

## License

MIT or Apache-2.0, at your choice.
