<p align="center"><img src="https://raw.githubusercontent.com/axvilab/laravel-duckdb-rs/main/assets/logo.png" alt="laravel-duckdb" width="128"></p>

# laravel-duckdb

[![Crates.io](https://img.shields.io/crates/v/laravel-duckdb.svg)](https://crates.io/crates/laravel-duckdb)
[![Docs.rs](https://docs.rs/laravel-duckdb/badge.svg)](https://docs.rs/laravel-duckdb)
[![CI](https://github.com/axvilab/laravel-duckdb-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/axvilab/laravel-duckdb-rs/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

[DuckDB](https://duckdb.org) for [Laravel Rust](https://crates.io/crates/laravel-rust): page views,
events and reports in a DuckDB file next to the application's own database, with queries written
the way `db::query!` is.

```rust
use laravel_duckdb as duck;

#[derive(duck::FromRow)]
pub struct TopPage {
    pub path: String,
    pub views: i64,
}

let top = duck::query!("SELECT path, count(*) AS views FROM page_views WHERE viewed_at >= {since} GROUP BY path")
    .heavy()
    .select_as::<TopPage>()
    .await?;
```

## Features

- `duck::query!` with typed rows, on threads of their own, so a slow report never holds up a page
- `duck::QueryBuilder` for queries put together at run time: optional filters, a sort column from an allowed list
- Fast inserts with `duck::append`, written in batches
- Transactions, and migrations compiled into the binary that run as the file opens
- The server owns the file; another process gets a clear error with its PID
- Retention rules and compaction, run in the server
- The application's PostgreSQL, SQLite or MySQL database attached as `app`, read-only
- Exports into Parquet, CSV and JSON, and old rows archived into Parquet by month
- Intervals bound from `laravel::time` spans, for `time_bucket`, gap filling and `ASOF JOIN`
- Rust functions and closures that SQL calls by name, on every connection
- Full-text search with `duck::search`, ranked by BM25, on DuckDB's `fts` index kept current
  as rows are written
- Embeddings as `Vec<f32>` in `FLOAT[N]` columns, and nearest neighbours by cosine distance
- The framework's `db_query` spans, `duck::listen`, and `refresh_duckdb` for tests
- SQL closed off from files, URLs and settings by default

## Installation

```toml
[dependencies]
laravel-duckdb = "0.5"
```

Register it in `src/app.rs`, with the migrations in `database/duckdb`:

```rust
use laravel_duckdb::RegistersDuckDb;

laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb");

Application::configure().duckdb(|duck| {
    duck.migrations(duck_migrations());
})
```

and point it at a file in `.env`: `DUCKDB_PATH=storage/app/analytics.duckdb`. DuckDB is compiled
from source into the binary, so the first build takes several minutes.
[Installation](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/start/installation.md)
goes on from here.

## Documentation

- [Start](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/index.md)
- [Queries and types](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/guide/queries.md)
- [Time series](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/guide/time-series.md)
- [Rust functions in SQL](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/guide/functions.md)
- [Full-text search](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/guide/search.md)
- [Vector search](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/guide/vectors.md)
- [One process owns the file](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/guide/one-process.md)
- [Settings](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/reference/settings.md)
- [Going live](https://github.com/axvilab/laravel-duckdb-rs/blob/main/docs/further/going-live.md)
- [Every page](https://github.com/axvilab/laravel-duckdb-rs/tree/main/docs)

## Testing

`cargo test --workspace --all-features` runs the tests of the application's database on SQLite;
`LARAVEL_DUCKDB_TEST_POSTGRES_URL` names a PostgreSQL database they may write to as well.

## Support

If laravel-duckdb saves you time, you can support its development by getting one of my books. They're about Rust and Laravel Rust, written for Laravel developers: [axvi.dev/books](https://axvi.dev/books).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
