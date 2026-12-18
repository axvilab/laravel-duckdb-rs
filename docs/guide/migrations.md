---
title: Migrations
summary: Change the DuckDB schema with migrations compiled into the binary, which run forward as the file opens.
order: 4
---

# Migrations

DuckDB migrations are Rust files in `database/duckdb`, as Laravel Rust's are in
`database/migrations`. `laravel_duckdb::migrations!` compiles them into the binary (see
[Installation](../start/installation.md#register-it)), and they run in name order on the default
connection as it opens.

## Make one

```shell
laravel make:duckdb-migration create_daily_views_table
laravel make:duckdb-migration add_referrer_to_page_views_table
laravel make:duckdb-migration backfill_views --table=page_views
```

Each writes a file named by the current UTC time, such as
`database/duckdb/2026_12_18_130000_create_daily_views_table.rs`. A name that starts with `create_`
gets a `CREATE TABLE`; one that ends with `_to_`, `_from_` or `_in_` and a table gets that table;
`--create=TABLE` and `--table=TABLE` name it.

## Write one

A migration has one `migrate` function. Taking `&mut duck::Transaction`, it runs in a
transaction, and its record in the `duckdb_migrations` table commits with it: on an error, both
roll back.

```rust
use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE page_views (
            path VARCHAR NOT NULL,
            status INTEGER,
            viewed_at TIMESTAMP NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
```

Taking `&duck::Connection`, it runs without a transaction, for work that commits in steps, and is
recorded once it returns `Ok`. If it fails halfway, the next run starts it from the top again, so
write it to run twice:

```rust
use laravel_duckdb as duck;

pub async fn migrate(db: &duck::Connection) -> laravel::Result<()> {
    duck::query!(db, "CREATE TABLE daily_views (day DATE PRIMARY KEY, views BIGINT NOT NULL)")
        .statement()
        .await?;
    duck::query!(
        db,
        "INSERT INTO daily_views SELECT CAST(viewed_at AS DATE), count(*) FROM page_views GROUP BY ALL"
    )
    .execute()
    .await?;

    Ok(())
}
```

Migrations only run forward; there's no `down`. To undo one, add another.

Await a migration's queries in the migration itself. A query from a task it starts with
`tokio::spawn` waits for the database to open, which waits for the migration, which never ends.

## When they run

As the default connection opens: in the server as it starts, and in any other process the first
time it opens the file. Each run records its migrations under one batch number. When one fails,
the file doesn't open: queries return `duck::Error::Migration` with its name and error, the
migrations before it stay applied, and the next open runs it again. The server tries every minute,
and logs the same failure once an hour.

## Commands

| Command | |
| --- | --- |
| `duckdb:migrate` | runs the pending migrations and lists them |
| `duckdb:migrate:status` | lists every migration, its batch and whether it ran |
| `duckdb:migrate:fresh` | drops every table, view, macro, sequence, type and schema, then runs every migration |
| `make:duckdb-migration NAME` | writes a new migration |

With `APP_ENV=production`, `duckdb:migrate` and `duckdb:migrate:fresh` ask first; `--force` runs
them without asking. They work on the file when the server doesn't hold it; while it does, they
print `duck::Error::Locked` with its PID. Restarting the server runs the pending migrations.

## Migrations of a package

A package registers its own migrations in its service provider. They run with the application's,
in name order:

```rust
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel_duckdb::DuckDbRegistrar;

laravel_duckdb::migrations!(fn stats_migrations = "database/duckdb");

pub struct StatsServiceProvider;

impl ServiceProvider for StatsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.duckdb().migrations(stats_migrations());
    }
}
```

The path is relative to the package's own `Cargo.toml`. Start the names of a package's migrations
with the time too, so they sort among the application's.

## Errors you may meet

- `duck::Error::Migration`: ``the DuckDB migration `...` failed: ...``, with the migration's error.
- `duck::Error::DuplicateMigrations`: two registered migrations have the same name, so the
  application doesn't start.
- `duck::Error::Locked` from a command: the server holds the file; restart the server instead.
- ``migration name `...` can only have letters, digits, and underscores``, from
  `make:duckdb-migration`.
- A compile error from `migrations!`: a file in the directory has no `migrate` function, or one
  with another parameter.
