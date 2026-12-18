---
title: Security
summary: What DuckDB's SQL may reach by default, and how to open it up for a connection that needs more.
order: 4
---

# Security

DuckDB's SQL can do much more than query tables: read any file the process can read, attach other
databases, fetch URLs, install extensions and change its own settings. laravel-duckdb closes all of
that by default, once a database is open and set up, so a query, even one built from what a user
typed, reaches only the database and the directories you allow.

## What's closed by default

| | By default |
| --- | --- |
| Files | SQL reads and writes files only in the allowed directories, `storage/app/exports` and `storage/archive`, besides the database's own files and its temporary directory. |
| Other databases and URLs | `ATTACH`, `httpfs` and the database extensions reach nothing once the database is open. |
| Extensions | DuckDB never downloads or loads one by itself; only those the config names load, as the database opens. SQL's `INSTALL` and `LOAD` fail. |
| Settings | Locked: SQL's `SET` and `RESET` fail, except for `schema` and `search_path`. |
| Bound values | Always values, never SQL text: `duck::query!` has no way to put a value into the SQL. |

Everything the config asks for happens before the database is closed off: its extensions load, and
the application's database is attached with `DUCKDB_ATTACH_APP_DATABASE=true`. Migrations run
after, under the same rules as queries.

## Allow a directory

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure().with_config(|config, _| {
        config.section_mut::<DuckDbConfig>().allow_directory("storage/reports");
    })
}
```

The directories are relative to the application's root, and hold for every connection. SQL reaches
the directories below them too. `duck::export` writes only into them, whatever the connection
allows, and refuses a path with `..` or a symbolic link that leads out.

A relative path in SQL, such as `read_parquet('storage/archive/...')`, starts at the directory the
process runs in: run the server from the application's root.

## Open a connection up

A connection that needs more, such as one that reads files from S3 with `httpfs`, opens up on its
own:

```rust
pub fn opened_up() -> ConnectionConfig {
    ConnectionConfig::file("storage/app/analytics.duckdb")
        .allow_external_access()
        .unlock_configuration()
        .max_temp_directory_size(ByteSize::gigabytes(20))
}
```

| Method | Variable | |
| --- | --- | --- |
| `.allow_external_access()` | `DUCKDB_EXTERNAL_ACCESS=true` | SQL reaches every file, other databases and URLs, as DuckDB does by itself |
| `.unlock_configuration()` | `DUCKDB_LOCK_CONFIGURATION=false` | SQL may change DuckDB's settings with `SET` |
| `.max_temp_directory_size(ByteSize)` | `DUCKDB_MAX_TEMP_DIRECTORY_SIZE` | caps the disk DuckDB fills with what doesn't fit in memory; 90% of the free disk by default |

Open up only a connection whose SQL you write yourself. An unlocked connection also lets SQL turn
on `hnsw_enable_experimental_persistence`, which keeps HNSW indexes in the file, where a crash can
break them: see [Vector search](../guide/vectors.md#an-hnsw-index).

## Commands and SQL from people

`duckdb:summarize` takes a query from whoever runs the command, and the rules above hold for it
too. If an admin page lets people type SQL, run it on a connection of its own, opened
`AccessMode::ReadOnly` on a copy of the file, with a `query_timeout` and a `memory_limit`.

## Secrets

The application database's password lives in a DuckDB secret in memory; it's not in
`duckdb_databases()`, the logs or the errors. Spans and `duck::listen` never see bound values; the
spans don't see literals in the SQL either.

## Errors you may meet

- `duck::Error::PathNotAllowed`: ``/etc/passwd isn't in a directory DuckDB may use; allow it with
  `DuckDbConfig::allow_directory` ``.
- ``Cannot change configuration option "threads" - the configuration has been locked``, as
  `duck::Error::Query`: SQL ran `SET`.
- `Permission Error: Attaching Postgres databases is disabled through configuration`: an `ATTACH`
  after the database opened, without external access.
- `Permission Error: Loading external extensions is disabled through configuration`: SQL ran
  `LOAD`.
