# Changelog

All notable changes to this package are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the package follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.6.0] - 2026-12-27

### Changed

- Laravel Rust 0.7 is required.

## [0.5.0] - 2026-12-22

### Changed

- Laravel Rust 0.5 is required.

## [0.4.0] - 2026-12-21

### Added

- `duck::QueryBuilder`, which puts a query together at run time, such as with optional filters
  and a sort column a request picks: `new(sql)`, `push(sql)` for SQL written in the code,
  `push_bind(value)` and `push_bind_list(values)` with the same types as `duck::query!`,
  `push_column(name, allowed)`, which appends a quoted column only when it's in the allowed list
  and a plain column name, and `build()`, which returns the same `duck::Query`.
- `duck::Error::ColumnNotAllowed`, from `push_column`.
- Guide: Putting a query together at run time.

### Changed

- An empty list binding fails with a message that says to leave the condition out.

## [0.3.0] - 2026-12-19

### Added

- `Extension::Fts` and `Extension::Vss` (`fts` and `vss` in `DUCKDB_EXTENSIONS`), installed by
  `duckdb:extensions:install`.
- `duck.search_index(SearchIndex::table("posts").columns(["title", "body"]))`: DuckDB's
  full-text index on a table of the default connection, built as the database opens when it's
  missing, its settings changed or its triggers are gone (as after a compaction), and kept
  current by DuckDB on inserts, appends and deletes. `SearchIndexTable::id`, and on
  `SearchIndex`: `stemmer(Stemmer)`, `stopwords(Stopwords)`, `ignore`, `keep_accents`,
  `keep_case`, `manual_refresh` and `rebuild_every`.
- `duck::search(table, text)`, which returns the matching rows with their BM25 `score`, best
  first, with `fields`, `all_terms`, `limit` and `heavy`.
- `duck::rebuild_search_index(table)` and `duckdb:search:rebuild [TABLE]`, which build an index
  again from all its rows, such as after updates.
- `duck::Error::UnknownSearchIndex` and `duck::Error::SearchIndex`.
- `Vec<f32>`, `[f32]` and `[f32; N]` bind as a `FLOAT[N]` array, and a `FLOAT[N]` column reads
  as `Vec<f32>` or `[f32; N]`, for embeddings.
- Guide pages: Full-text search and Vector search, with nearest neighbours by
  `array_cosine_distance` and an HNSW index on a connection in memory.

## [0.2.0] - 2026-12-18

### Added

- `jiff::Span`, `jiff::SignedDuration` and `std::time::Duration` bind as a DuckDB `INTERVAL`, so
  `time_bucket({every}, viewed_at)` takes `5.minutes()`; an `INTERVAL` column reads as a `Span`,
  or as a `SignedDuration` when it has no months.
- `duck.function(name, function)` and `duck.volatile_function(name, function)` on the DuckDB
  builder: a Rust function or closure that SQL calls by name, registered on every connection as
  its database opens. `ScalarFunction`, `FunctionArg` and `FunctionOutput` name the shapes it
  takes: up to four `bool`, `i32`, `i64`, `f64`, `&str`, `String` or `jiff::Timestamp`
  arguments, and one of those, an `Option` or a `Result` as its result.
- Guide pages: Time series (`time_bucket`, gap filling, `ASOF JOIN`, `PIVOT`, `QUALIFY`,
  `approx_count_distinct`) and Rust functions in SQL.

## [0.1.0] - 2026-12-18

The first release: DuckDB for Laravel Rust 0.4.

### Added

- The `bundled` feature, on by default, compiles DuckDB with its Parquet and JSON support into
  the binary; docs.rs builds the documentation without it.
- `Application::configure().duckdb(|duck| ..)`, which reads `DuckDbConfig` from `DUCKDB_*`
  variables and makes the server the process that owns the DuckDB files: it opens them as it
  starts, and writes everything and closes them as it stops. Calling it twice adds to the first
  call.
- `DuckDbConfig` with named connections (`add_connection`) and allowed directories
  (`allow_directory`), and `ConnectionConfig` with the file or memory, `AccessMode`, reader
  threads, DuckDB threads, `ByteSize` limits for memory and temporary disk, a query timeout,
  append batching, extensions and the application's database.
- `duck::query!` with `{value}`, `{value.field}` and `{...values}` bindings, and `select`,
  `select_one`, `select_as`, `select_one_as`, `scalar`, `execute`, `statement`, `unprepared` and
  `heavy`; `duck::connection(name)` for named connections.
- `#[derive(duck::FromRow)]` and `#[derive(duck::IntoRow)]` with `#[db(rename = "..")]` and
  `#[db(json)]`; `Decode` and `Encode` for integers, floats, `bool`, strings, bytes, `jiff` types,
  `uuid`, `serde_json::Value` and `Json<T>`.
- A writer thread and two lanes of readers per connection; a query whose caller goes away is
  cancelled in DuckDB, and `DUCKDB_QUERY_TIMEOUT` caps any query.
- `duck::append` and `duck::flush`: rows queued for the writer and written in batches through
  DuckDB's appender, every `DUCKDB_FLUSH_EVERY` or `DUCKDB_FLUSH_ROWS`, with a queue of
  `DUCKDB_QUEUE_ROWS` that refuses a batch with `duck::Error::QueueFull` when full.
- `duck::transaction` and `duck::transaction_with_attempts`, with `duck::query!(tx, "...")`;
  queries inside that don't take the transaction join it.
- Migrations: `laravel_duckdb::migrations!`, run forward in name order as the default connection
  opens and recorded with a batch number in `duckdb_migrations`; registered by the application or
  by a package with `DuckDbRegistrar`. Commands `duckdb:migrate`, `duckdb:migrate:status`,
  `duckdb:migrate:fresh` and `make:duckdb-migration`.
- `duck::is_owner()` and `duck::close()`; `duck::Error::Locked { pid, path }` when another process
  holds the file, logged by the server once and then once an hour while it stays held.
- `Retention` rules, which delete old rows in the server and checkpoint, and
  `duck.compaction(..)` and `duckdb:compact`, which copy the file into a new one without the space
  of deleted rows.
- `duckdb:status`, `duckdb:summarize` and `duckdb:extensions:install`; `Extension` (`Postgres`,
  `Sqlite`, `MySql`, `Icu`, `Httpfs`), loaded only when the config names them, never downloaded
  by DuckDB itself.
- With the `postgres`, `sqlite` or `mysql` feature: the application's database attached as `app`,
  read-only, its credentials in a DuckDB secret (`DUCKDB_ATTACH_APP_DATABASE`,
  `ConnectionConfig::attach_app_database`, `duck::attach_app_database`); and `duckdb:archive`,
  which moves a table's old rows into Parquet files by year and month, checked before the rows are
  deleted.
- `duck::export(query, path, Format::Parquet | Format::Csv | Format::Json)`, into the allowed
  directories only.
- Safe by default: once a database is open, its SQL reaches only the allowed directories, no other
  database or URL, and can't change DuckDB's settings; `DUCKDB_EXTERNAL_ACCESS`,
  `DUCKDB_LOCK_CONFIGURATION` and `DUCKDB_MAX_TEMP_DIRECTORY_SIZE`.
- Each query, and each transaction's `BEGIN`, `COMMIT` and `ROLLBACK`, runs in the framework's
  `db_query` span with `db.system.name = "duckdb"` and its SQL without values; `duck::listen`
  and `duck::QueryInfo`, in the shape of `db::listen`.
- `.refresh_duckdb()` on a test application: a migrated database of its own in memory for each
  test.
- `duck::Error`, with a variant for each case a caller may handle.
- Documentation in `docs/`.
