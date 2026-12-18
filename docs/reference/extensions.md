---
title: Extensions
summary: The DuckDB extensions a connection may load, how they're installed ahead of time, and where they live.
order: 5
---

# Extensions

Some of DuckDB lives in extensions, downloaded from DuckDB's repository. Here DuckDB never
downloads or loads one by itself: a connection loads the extensions its config names, as it opens,
and they're installed ahead of time with `duckdb:extensions:install`.

| `Extension` | `DUCKDB_EXTENSIONS` | |
| --- | --- | --- |
| `Extension::Postgres` | `postgres` | attaches PostgreSQL databases |
| `Extension::Sqlite` | `sqlite` | attaches SQLite databases |
| `Extension::MySql` | `mysql` | attaches MySQL and MariaDB databases |
| `Extension::Icu` | `icu` | time zones and collations, such as for `TIMESTAMPTZ` arithmetic |
| `Extension::Httpfs` | `httpfs` | reads and writes files over HTTP and S3 |
| `Extension::Fts` | `fts` | full-text search: [search indexes](../guide/search.md) |
| `Extension::Vss` | `vss` | HNSW indexes for [vector search](../guide/vectors.md#an-hnsw-index), on a connection in memory |

Parquet and JSON are compiled into the binary and need nothing.

## Enable

```ini
DUCKDB_EXTENSIONS=postgres,icu
```

or `ConnectionConfig::extension(Extension::Postgres)` in code. A query that needs an extension the
connection doesn't load fails, and so does SQL's own `LOAD` or `INSTALL`.

## Install

```shell
laravel duckdb:extensions:install
```

downloads every extension some connection loads, for the DuckDB version and platform of the
binary, and skips those installed already. Run it where the server runs, at deploy, before the
server starts: a connection whose extension isn't installed doesn't open.

## Where they live

`~/.duckdb/extensions` of the user the server runs as, unless `DUCKDB_EXTENSION_DIRECTORY` names
another directory, from the application's root. To ship the extensions with the application,
such as in a container image without network at runtime, install them into a directory of the
application at build time and point the variable at it:

```ini
DUCKDB_EXTENSION_DIRECTORY=storage/duckdb/extensions
```

`httpfs` reaches the network, so it also needs `DUCKDB_EXTERNAL_ACCESS=true`; see
[Security](../further/security.md).

## Errors you may meet

- `duck::Error::ExtensionNotInstalled`: ``the DuckDB extension `postgres` isn't installed; install
  it with `duckdb:extensions:install` ``.
- `duck::Error::ExtensionNotEnabled`: ``the DuckDB extension `postgres` isn't enabled; add
  `.extension(Extension::Postgres)` to the connection, or `postgres` to `DUCKDB_EXTENSIONS` ``;
  for `fts`, a search index is registered on a default connection that doesn't load it.
- A network error from `duckdb:extensions:install`: the machine can't reach DuckDB's repository;
  install on a machine that can and copy the directory.
