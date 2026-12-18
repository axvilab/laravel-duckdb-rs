# Changelog

All notable changes to this package are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the package follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- `Application::configure().duckdb(|duck| ..)` reads `DuckDbConfig` from `DUCKDB_*` variables and
  makes the server the process that owns the DuckDB files: it opens them as it starts, and
  checkpoints and closes them as it stops.
- `laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb")` and `Migrations`:
  migrations compiled into the binary, with `migrate(tx: &mut duck::Transaction)` in a
  transaction or `migrate(db: &duck::Connection)` without one, forward only, in name order,
  recorded with a batch number in the `duckdb_migrations` table. Registered with
  `duck.migrations(..)` on the `DuckDb` builder, or from a package with
  `DuckDbRegistrar::duckdb()`; duplicate names stop the application from starting.
- The default connection runs its pending migrations as it opens, before its first query, in
  whichever process opens it; a failed migration is `duck::Error::Migration` and runs again on
  the next open.
- `duckdb:migrate` and `duckdb:migrate:fresh`, which ask first in production unless `--force`,
  `duckdb:migrate:status`, and `make:duckdb-migration` with `--create` and `--table`. A command
  stopped by the server's lock prints the server's PID and what to do.
- `DuckDbConfig` with named connections (`add_connection`), and `ConnectionConfig` with the file or
  memory, `AccessMode`, reader threads, DuckDB threads, `MemoryLimit` and a query timeout.
- `duck::query!` with `{value}` and `{...values}` bindings, and `select`, `select_one`, `select_as`,
  `select_one_as`, `scalar`, `execute`, `statement`, `unprepared` and `heavy`.
- `duck::connection(name)` for named connections.
- `#[derive(duck::FromRow)]` with `#[db(rename = "..")]` and `#[db(json)]`; `Decode` and `Encode`
  for integers, floats, `bool`, strings, bytes, `jiff` types, `uuid`, `serde_json::Value` and
  `Json<T>`.
- A writer thread and two reader lanes per connection; a dropped query is cancelled in DuckDB.
- `duck::append` and `duck::flush`: rows queued for the writer and written in batches through
  DuckDB's appender, every `DUCKDB_FLUSH_EVERY` or `DUCKDB_FLUSH_ROWS`; a queue of
  `DUCKDB_QUEUE_ROWS` rows that refuses a batch with `duck::Error::QueueFull` when full. Write
  queries and transactions write the appended rows first.
- `#[derive(duck::IntoRow)]` with `#[db(rename = "..")]` and `#[db(json)]`, and `IntoRow` for
  tuples.
- `duck::transaction` and `duck::transaction_with_attempts`, with `duck::query!(tx, "...")`;
  queries inside that don't take the transaction join it.
- `Connection::append`, `flush`, `transaction` and `transaction_with_attempts` for named
  connections.
- `duck::Error`, with `Locked { pid, path }` when another process holds the file, `Conflict`,
  `NestedTransaction`, `QueueFull`, `Migration` and `DuplicateMigrations`.
- `duck::is_owner()` and `duck::close()`. Closing writes the appended rows and checkpoints within
  the server's `shutdown_timeout`, then drops what's left and logs it.
- While another process holds the file, the server logs it once and then once an hour, not on
  every try.
