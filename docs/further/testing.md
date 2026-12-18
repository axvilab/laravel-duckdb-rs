---
title: Testing
summary: Give each test a DuckDB database of its own with refresh_duckdb, and check the queries it runs with duck::listen.
order: 1
---

# Testing

`.refresh_duckdb()` on the test application's builder gives each test a DuckDB database of its
own, in memory, with every migration run, in the shape of Laravel Rust's `.refresh_database()`.

## A database for each test

In the tests' `configure`, next to `refresh_database` if the application has one:

```rust
fn configure() -> ApplicationBuilder {
    app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
}
```

with `use laravel_duckdb::RegistersDuckDb;`. The default connection then lives in memory, whatever
`DUCKDB_PATH` says, and opens as the application boots, running the migrations. Each test
application has its own, so tests that run at the same time never see each other's rows, and none
writes the development database. Other connections stay as they're configured.

A test uses DuckDB as the application does:

```rust
#[laravel::test]
async fn a_page_view_shows_in_the_top_pages() {
    let app = configure().create();

    let top = app
        .scope(async || {
            stats::record("/pricing".to_owned(), 200).await?;
            duck::flush().await?;
            stats::top_pages(Timestamp::UNIX_EPOCH).await
        })
        .await
        .unwrap();

    assert_eq!(top[0].path, "/pricing");
    assert_eq!(top[0].views, 1);
}
```

`duck::flush` waits until the appended rows are written, so the query sees them.

## Check the queries

`duck::listen` hears each query that succeeds, with its SQL, connection and time
([Tracing](tracing.md)). A test can count them:

```rust
#[laravel::test]
async fn the_top_pages_take_one_query() {
    let app = configure().create();

    let queries = app
        .scope(async || {
            let queries = Arc::new(Mutex::new(Vec::new()));
            let heard = Arc::clone(&queries);
            duck::listen(move |query| heard.lock().unwrap().push(query.sql.clone()));
            stats::top_pages(Timestamp::UNIX_EPOCH).await.unwrap();
            queries
        })
        .await;

    assert_eq!(queries.lock().unwrap().len(), 1);
}
```

## Retention and compaction

They run in the server as ticks, which a test runs by name: `app.tick("duckdb-retention")` and
`app.tick("duckdb-compaction")`. Compaction needs a file, so such a test sets `DUCKDB_PATH` to a
file in a temporary directory instead of `refresh_duckdb`.

## Errors you may meet

- `` `refresh_duckdb` replaces the DuckDB database, so it only runs when `APP_ENV` is `testing` ``:
  the application isn't a test application, which `for_testing` makes.
- `duck::Error::Migration` as the application boots: a migration fails on an empty database.
- ``DuckDB isn't set up: call `.duckdb(..)` on the application's builder``: a test application built
  without `.duckdb(..)` or `.refresh_duckdb()`.
