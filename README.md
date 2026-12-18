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
- `#[derive(duck::FromRow)]` with `#[db(rename = "..")]` and `#[db(json)]`
- Integers, floats, `bool`, strings, bytes, `jiff` timestamps, dates, times and date-times,
  `uuid`, JSON
- A writer thread and two lanes of readers, so a slow report never holds up a quick read
- A query stops in DuckDB when its request goes away, or after `DUCKDB_QUERY_TIMEOUT`
- The server owns the file: it opens it as it starts and checkpoints it as it stops; another
  process gets `duck::Error::Locked` with the server's PID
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

## One process owns the file

DuckDB lets one process at a time open a database file. Here that process is the server. A queue
worker or a command that opens the file while the server runs gets `duck::Error::Locked`, with
the server's PID, in a few milliseconds. `duck::is_owner()` tells a command whether it may work
on the file itself, and `duck::close()` checkpoints and closes the file when such a command is
done.

## License

MIT or Apache-2.0, at your choice.
