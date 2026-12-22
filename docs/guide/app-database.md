---
title: The application's database
summary: Attach the application's own PostgreSQL, SQLite or MySQL database to DuckDB as app, read-only, and join its tables with DuckDB's.
order: 7
---

# The application's database

DuckDB reads the application's own database through an extension, so one query can join its
orders with DuckDB's page views. It's attached as `app`, read-only, from the default connection of
Laravel Rust's `database` config (`DATABASE_URL`).

## Turn it on

Enable the feature for the application's database, in `Cargo.toml`:

```toml
laravel-duckdb = { version = "0.5", features = ["postgres"] } # or "sqlite", "mysql"
```

and the extension, and the attach, in `.env`:

```ini
DUCKDB_EXTENSIONS=postgres
DUCKDB_ATTACH_APP_DATABASE=true
```

| Database | Feature | Extension |
| --- | --- | --- |
| PostgreSQL | `postgres` | `postgres` |
| SQLite | `sqlite` | `sqlite` |
| MySQL, MariaDB | `mysql` | `mysql` |

DuckDB never downloads an extension by itself. Install it once where the server runs, such as at
deploy:

```shell
laravel duckdb:extensions:install
```

[Extensions](../reference/extensions.md) says where it goes and how to ship it with the application.

## Query it

```rust
let rows = duck::query!(
    "SELECT o.status, count(*) AS orders, count(v.path) AS views
     FROM app.orders o LEFT JOIN page_views v ON v.path = '/orders/' || o.id
     GROUP BY o.status"
)
.heavy()
.select()
.await?;
```

DuckDB reads the rows from the application's database as the query runs, so the numbers are always
current, and a query that scans a large table loads that database too: run such reports on the
heavy lane, and archive old rows (see [Exports and archives](export-archive.md)).

A write to `app.orders` fails: the database is attached read-only.

## Who does the work

Attaching is about convenience and joins, not speed. DuckDB's `postgres` extension sends to
PostgreSQL whatever PostgreSQL can run itself: a report over `app.orders` with `date_trunc`, a
filter and a `GROUP BY` reaches PostgreSQL as one `COPY (SELECT .. GROUP BY ..)`, so it runs at
PostgreSQL's speed and on its CPU. When the query uses something only DuckDB has, such as
`time_bucket`, DuckDB reads the columns it needs over several connections and groups them itself:
faster for a large scan, but PostgreSQL still reads and sends every row.

On 10 million orders, a three-year report per month and country took about 2.9 s through the
attached database, the same as in PostgreSQL alone, 0.7 s with `time_bucket`, and 60 ms once the
rows were copied into a DuckDB table. For a report that runs often, copy its rows in, for example
with an `INSERT INTO .. SELECT .. FROM app.orders` in a tick, or archive them. For a narrow report
that PostgreSQL answers from an index, such as one month, PostgreSQL alone is the better choice.

## Columns with a time zone

`timestamps()` makes `timestamp` columns, which DuckDB truncates and groups without help. Columns
made by `timestamps_tz()` are `timestamp with time zone`: `date_trunc` on them needs the `icu`
extension (`DUCKDB_EXTENSIONS=postgres,icu`), and then cuts days and months in the time zone of
the machine. Convert to UTC first so the groups don't depend on the server:

```sql
SELECT date_trunc('month', timezone('UTC', created_at)) AS month, count(*) FROM app.orders GROUP BY ALL
```

## When it's attached

With `DUCKDB_ATTACH_APP_DATABASE=true`, it's attached as the DuckDB file opens, before the first
query. In code, the same is `ConnectionConfig::attach_app_database()`:

```rust
pub fn settings() -> ConnectionConfig {
    ConnectionConfig::file("storage/app/analytics.duckdb")
        .extension(Extension::Postgres)
        .attach_app_database()
}
```

`duck::attach_app_database()` attaches it later, from code:

```rust
duck::attach_app_database().await?;
```

Once a database is open, DuckDB attaches nothing more unless the connection allows external
access ([Security](../further/security.md)). By default, then, this call succeeds only when the
database is attached already, and does nothing: attach it as the file opens.

## Credentials

The user and password go into a DuckDB secret that lives in memory. They're not in
`duckdb_databases()`, in the logs or in the errors: an error that quotes the password shows `***`.
The URL's other settings, such as `sslmode=require`, go to the database as they are.

## Errors you may meet

- `duck::Error::ExtensionNotEnabled(Extension::Postgres)`: the connection doesn't load the
  extension; add it to `DUCKDB_EXTENSIONS`.
- `duck::Error::ExtensionNotInstalled(Extension::Postgres)`: the extension isn't installed, so the
  file didn't open; run `duckdb:extensions:install`.
- `duck::Error::AppDatabase`: the application's database can't be attached, with the reason: no
  `DATABASE_URL`, a SQLite database in memory, a database DuckDB can't read, or an attach after
  the file opened without external access.
- `duck::Error::Query`: DuckDB couldn't connect, such as with a wrong password or a server that's
  down. With `DUCKDB_ATTACH_APP_DATABASE=true` the file doesn't open until it can; the server tries
  again every minute.
