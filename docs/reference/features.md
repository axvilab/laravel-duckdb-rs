---
title: Cargo features
summary: The Cargo features of laravel-duckdb: one for each database the application may run on, and the DuckDB build.
order: 4
---

# Cargo features

Without features, laravel-duckdb has everything but the application's own database. A feature
adds attaching it to DuckDB and `duckdb:archive`, for the database the application runs on:

| Feature | Adds |
| --- | --- |
| `postgres` | the application's PostgreSQL database, through DuckDB's `postgres` extension |
| `sqlite` | the application's SQLite database, through DuckDB's `sqlite` extension |
| `mysql` | the application's MySQL or MariaDB database, through DuckDB's `mysql` extension |

```toml
laravel-duckdb = { version = "0.4", features = ["postgres"] }
```

Each feature also turns on Laravel Rust's driver for that database, as the application does
itself.

`bundled` is on by default: it compiles DuckDB, with its Parquet and JSON support, into your
binary, so exports and archives need no feature of their own. Leave it on. Without it the crate
still compiles but has no DuckDB to link, which is only useful for building documentation.

See [The application's database](../guide/app-database.md).
