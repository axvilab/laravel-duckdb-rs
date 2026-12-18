---
title: Settings
summary: Every DUCKDB_ variable, and the builder methods of DuckDbConfig, ConnectionConfig and the DuckDB builder.
order: 1
---

# Settings

The default connection reads its settings from `DUCKDB_*` variables. More connections, and every
setting of each, are set in code with `DuckDbConfig` and `ConnectionConfig`. An invalid value stops
the application from starting, and names the variable.

## Variables

| Variable | Default | |
| --- | --- | --- |
| `DUCKDB_PATH` | `storage/app/database.duckdb` | the database file, from the application's root, or `:memory:` |
| `DUCKDB_READERS` | `4` | threads for quick reads |
| `DUCKDB_HEAVY_READERS` | `2` | threads for `.heavy()` reads |
| `DUCKDB_THREADS` | one per core | threads DuckDB may use for one query |
| `DUCKDB_MEMORY_LIMIT` | 80% of the memory | most memory DuckDB may use, such as `4GB`, `512MB` or `2GiB` |
| `DUCKDB_MAX_TEMP_DIRECTORY_SIZE` | 90% of the free disk | most disk DuckDB may use for work that doesn't fit in memory, such as `20GB` |
| `DUCKDB_QUERY_TIMEOUT` | none | seconds a query may wait and run |
| `DUCKDB_FLUSH_EVERY` | `1` | seconds an appended row may wait before it's written |
| `DUCKDB_FLUSH_ROWS` | `10000` | appended rows written at once, without waiting |
| `DUCKDB_QUEUE_ROWS` | `100000` | appended rows that may wait for the writer |
| `DUCKDB_EXTENSIONS` | none | extensions to load, separated by commas, such as `postgres,icu` |
| `DUCKDB_EXTENSION_DIRECTORY` | `~/.duckdb/extensions` | where extensions are installed and loaded from |
| `DUCKDB_ATTACH_APP_DATABASE` | `false` | attaches the application's database as `app` as the file opens, with a database feature |
| `DUCKDB_EXTERNAL_ACCESS` | `false` | lets SQL reach files outside the allowed directories, other databases and URLs |
| `DUCKDB_LOCK_CONFIGURATION` | `true` | stops SQL from changing DuckDB's settings with `SET` |

Sizes take `B`, `KB`, `MB`, `GB` and `TB` in powers of 1000, and `KiB`, `MiB`, `GiB` and `TiB` in
powers of 1024. The server's `SERVER_SHUTDOWN_TIMEOUT` is also the longest closing a database may
take.

## More connections

Add a connection with `DuckDbConfig::add_connection`, in `with_config`:

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure().with_config(|config, _| {
        config.section_mut::<DuckDbConfig>().add_connection(
            "archive",
            ConnectionConfig::file("storage/app/archive.duckdb")
                .access_mode(AccessMode::ReadOnly)
                .memory_limit(ByteSize::gigabytes(2))
                .query_timeout(Duration::from_secs(30)),
        );
    })
}
```

with `use laravel_duckdb::{AccessMode, ByteSize, ConnectionConfig, DuckDbConfig};`. A connection
named `default` replaces the one the variables set. `duck::connection("archive")?` reaches it, and it
opens on its first query; the server opens every connection as it starts.

## `DuckDbConfig`

| Field or method | |
| --- | --- |
| `default` | the name of the connection `duck::query!` uses; `default` |
| `add_connection(name, ConnectionConfig)` | adds a connection, or replaces the one with that name |
| `allow_directory(path)` | lets SQL read and write files in a directory, and `duck::export` write into it; `storage/app/exports` and `storage/archive` are allowed by default |
| `extension_directory` | `DUCKDB_EXTENSION_DIRECTORY` |

## `ConnectionConfig`

| Method | Variable |
| --- | --- |
| `ConnectionConfig::file(path)` | `DUCKDB_PATH` |
| `ConnectionConfig::memory()` | `DUCKDB_PATH=:memory:` |
| `.access_mode(AccessMode::ReadOnly)` | none: `AccessMode::ReadWrite` by default |
| `.readers(NonZeroUsize)` | `DUCKDB_READERS` |
| `.heavy_readers(NonZeroUsize)` | `DUCKDB_HEAVY_READERS` |
| `.threads(NonZeroUsize)` | `DUCKDB_THREADS` |
| `.memory_limit(ByteSize)` | `DUCKDB_MEMORY_LIMIT` |
| `.max_temp_directory_size(ByteSize)` | `DUCKDB_MAX_TEMP_DIRECTORY_SIZE` |
| `.query_timeout(Duration)` | `DUCKDB_QUERY_TIMEOUT` |
| `.flush_every(Duration)` | `DUCKDB_FLUSH_EVERY` |
| `.flush_rows(NonZeroUsize)` | `DUCKDB_FLUSH_ROWS` |
| `.queue_rows(NonZeroUsize)` | `DUCKDB_QUEUE_ROWS` |
| `.extension(Extension)` | `DUCKDB_EXTENSIONS` |
| `.attach_app_database()` | `DUCKDB_ATTACH_APP_DATABASE=true` |
| `.allow_external_access()` | `DUCKDB_EXTERNAL_ACCESS=true` |
| `.unlock_configuration()` | `DUCKDB_LOCK_CONFIGURATION=false` |

`ByteSize::bytes`, `ByteSize::megabytes` and `ByteSize::gigabytes` make a size, and `"4GB".parse()`
reads one.

## The DuckDB builder

`Application::configure().duckdb(|duck| ..)` registers DuckDB, with `RegistersDuckDb` in scope.
The builder `duck` takes:

| Method | |
| --- | --- |
| `.migrations(duck_migrations())` | the migrations of [`migrations!`](../guide/migrations.md) |
| `.retention(Retention::table(..).keep(..))` | a [retention rule](../guide/retention.md) |
| `.compaction(interval)` | compacts the default connection's file in the server every `interval` |
| `.function("slugify", slugify)` | a [Rust function](../guide/functions.md) SQL calls by name, on every connection |
| `.volatile_function("next_number", next_number)` | the same, called for every row |
| `.search_index(SearchIndex::table(..).columns(..))` | a [full-text index](../guide/search.md#every-setting) on a table of the default connection |

Calling `.duckdb(..)` again adds to the first call. A package reaches the same builder with
`app.duckdb()` and `DuckDbRegistrar` in its service provider. `.refresh_duckdb()` on a test
application gives each test a database of its own: see [Testing](../further/testing.md).
