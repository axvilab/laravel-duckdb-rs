---
title: Exports and archives
summary: Write a query's rows into Parquet, CSV or JSON files, and move old rows of the application's database into Parquet files by month.
order: 8
---

# Exports and archives

`duck::export` writes the rows of a query into a file, for a download, another system or a backup.
`duckdb:archive` moves a table's old rows out of the application's database into Parquet files,
which DuckDB reads back with plain SQL.

## Export a query

```rust
let rows = duck::export(
    duck::query!("SELECT * FROM page_views WHERE viewed_at >= {since}"),
    "storage/app/exports/page-views.parquet",
    Format::Parquet,
)
.await?;
```

with `use laravel_duckdb::{self as duck, Format};`. It replaces the file, returns how many rows it
wrote, and makes the directories on the way.

| Format | File |
| --- | --- |
| `Format::Parquet` | Parquet, compressed with zstd |
| `Format::Csv` | CSV with a header row |
| `Format::Json` | JSON, one object per line |

The query runs on the heavy readers, or in its transaction when it's built with `tx`, so an export
inside a transaction sees the transaction's writes.

## Where files may go

A relative path starts at the application's root. The file must be inside a directory the config
allows, after symbolic links are followed: `storage/app/exports` and `storage/archive` by default.
Allow another one in `with_config`:

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure().with_config(|config, _| {
        config.section_mut::<DuckDbConfig>().allow_directory("storage/reports");
    })
}
```

The same directories are the only ones SQL may read and write files in, such as with
`read_parquet`; [Security](../further/security.md) explains.

## Archive old rows

With a feature for the application's database (see [The application's database](app-database.md)),
`duckdb:archive` moves a table's old rows into Parquet files, one directory per year and month:

```shell
laravel duckdb:archive orders --older-than 1y --dry-run
laravel duckdb:archive orders --older-than 1y
laravel duckdb:archive audits --older-than 90d --column logged_at --to storage/cold
```

In one transaction on the application's database, it writes the rows older than the age, by
`created_at` unless `--column` names another, into
`storage/archive/orders/year=2025/month=3/...`, reads the files back to check they hold every row,
and deletes the rows. When a count differs, it rolls back and removes the files it wrote.

| Option | |
| --- | --- |
| `--older-than AGE` | how old a row must be to move, such as `90d`, `6 months` or `1y` |
| `--column NAME` | the column of each row's time; `created_at` by default |
| `--to DIRECTORY` | where the files go, from the application's root; `storage/archive` by default |
| `--dry-run` | counts the rows that would move, and moves none |
| `--force` | runs without asking in production |

It works on the application's database only, through a DuckDB database of its own in memory, so it
runs while the server holds the DuckDB file. Run it from the scheduler, such as once a month.

## Read the archive back

The archive is plain Parquet, so a query reads it with `read_parquet`, by a path from the directory
the server runs in, its root:

```rust
let months = duck::query!(
    "SELECT year, month, count(*) AS orders, sum(total) AS total
     FROM read_parquet('storage/archive/orders/**/*.parquet', hive_partitioning = true)
     GROUP BY ALL ORDER BY ALL"
)
.heavy()
.select()
.await?;
```

`hive_partitioning = true` reads `year` and `month` from the directory names. An archive written
`--to` another directory is read once that directory is allowed, as above.

## Errors you may meet

- `duck::Error::PathNotAllowed`: ``storage/app/database.duckdb isn't in a directory DuckDB may use;
  allow it with `DuckDbConfig::allow_directory` ``, for a path outside the allowed directories, or
  with `..` in it.
- `rows read back from the files: 1 instead of 2, so nothing was archived; the table changed while
  it ran`: rows changed between the count and the move; run it again.
- ``the DuckDB extension `postgres` isn't enabled``: `duckdb:archive` needs the extension of the
  application's database in `DUCKDB_EXTENSIONS`.
- ``isn't a table or column name of letters, digits and underscores``: `duckdb:archive` takes plain
  names only.
