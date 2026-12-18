---
title: laravel-duckdb
summary: DuckDB for Laravel Rust, for analytics next to the application's own database, with queries written the way db::query! is.
order: 1
---

# laravel-duckdb

laravel-duckdb puts [DuckDB](https://duckdb.org) inside a [Laravel Rust](https://crates.io/crates/laravel-rust)
application. DuckDB is a database for analytics, made to count, sum and group many rows at once,
in one file next to your application. Your orders stay in PostgreSQL, SQLite or MySQL; the
page views, events and reports go to DuckDB. With `use laravel_duckdb as duck;` and
`laravel::time::Timestamp`:

```rust
#[derive(duck::FromRow)]
pub struct TopPage {
    pub path: String,
    pub views: i64,
}

pub async fn top_pages(since: Timestamp) -> duck::Result<Vec<TopPage>> {
    duck::query!(
        "SELECT path, count(*) AS views FROM page_views
         WHERE viewed_at >= {since}
         GROUP BY path ORDER BY views DESC LIMIT 10"
    )
    .heavy()
    .select_as::<TopPage>()
    .await
}
```

The words are the framework's: `duck::query!` binds `{since}` as a value, never as SQL text, as
`db::query!` does, and `select_as`, `scalar`, `execute`, `transaction` and `migrations!` work the
same way.

## What it does

- Queries with typed rows, on threads of their own, so a slow report never holds up a page.
- Fast inserts that are written in batches, for events you record on every request.
- Migrations compiled into the binary, run as the file opens.
- Old rows deleted by rules, and the file compacted to give their space back.
- The application's own database attached as `app`, so one query joins both.
- Exports into Parquet, CSV and JSON, and old rows moved from the application's database into
  Parquet files.
- Counts per minute, hour or day, with the interval bound as a value.
- Rust functions that SQL calls by name.
- Full-text search ranked by BM25, its index kept current as rows are written.
- Embeddings stored as `FLOAT` arrays, and their nearest neighbours.
- SQL closed off from the rest of the machine by default.

## Where to start

- [Installation](start/installation.md) adds it to an application.
- [Your first query](start/first-query.md) records page views and reads the top pages back.
- [One process owns the file](guide/one-process.md) explains the one rule DuckDB brings: only one
  process can write a database file, and here that's the server.
