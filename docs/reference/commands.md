---
title: Commands
summary: Every duckdb command and make:duckdb-migration, with their options.
order: 2
---

# Commands

The commands come with `.duckdb(..)` on the application's builder. Those that open the DuckDB file
run when no server holds it; while one does, they print `duck::Error::Locked` with its PID and what
to do instead, and exit with 1.

| Command | Opens the file | |
| --- | --- | --- |
| `duckdb:migrate` | yes | runs the pending migrations |
| `duckdb:migrate:status` | yes | lists every migration, its batch and whether it ran |
| `duckdb:migrate:fresh` | yes | drops everything in the database, then runs every migration |
| `make:duckdb-migration NAME` | no | writes a new migration into `database/duckdb` |
| `duckdb:status` | yes | the DuckDB version, the file and its write-ahead log, each table's rows, the pending migrations, the appended rows waiting |
| `duckdb:summarize TARGET` | yes | DuckDB's `SUMMARIZE` of a table, or of a query that starts with `SELECT`, `FROM` or `WITH` |
| `duckdb:compact` | yes | copies the file into a new one without the space deleted rows left |
| `duckdb:extensions:install` | no | downloads the extensions the connections load |
| `duckdb:search:rebuild [TABLE]` | yes | builds every [search index](../guide/search.md) again, or the one of `TABLE` |
| `duckdb:archive TABLE` | no | moves old rows of the application's database into Parquet files, with a database feature |

## Options

| Option | Commands | |
| --- | --- | --- |
| `--force` | `duckdb:migrate`, `duckdb:migrate:fresh`, `duckdb:archive` | runs without asking when `APP_ENV=production` |
| `--connection=NAME` | `duckdb:status`, `duckdb:summarize`, `duckdb:compact` | another connection than the default |
| `--create=TABLE` | `make:duckdb-migration` | writes a `CREATE TABLE` for the table |
| `--table=TABLE` | `make:duckdb-migration` | names the table the migration changes |
| `--older-than AGE` | `duckdb:archive` | how old a row must be to move, such as `90d` or `1y` |
| `--column NAME` | `duckdb:archive` | the column of each row's time; `created_at` by default |
| `--to DIRECTORY` | `duckdb:archive` | where the files go; `storage/archive` by default |
| `--dry-run` | `duckdb:archive` | counts the rows that would move, and moves none |

## Examples

```shell
laravel duckdb:status
laravel duckdb:summarize page_views
laravel duckdb:summarize "SELECT path, status FROM page_views WHERE status >= 500"
laravel duckdb:migrate --force
laravel duckdb:archive orders --older-than 1y --dry-run
```

`duckdb:status` opens a connection that isn't open just to look, without running its migrations,
and closes it again.
