---
title: Your first query
summary: Make a table with a migration, record page views into it, and read the most viewed pages back.
order: 2
---

# Your first query

This page records each page view of an application in DuckDB and reads the ten most viewed pages
back: a migration, a fast insert and a query.

## The table

Make a migration:

```shell
laravel make:duckdb-migration create_page_views_table
```

It writes `database/duckdb/2026_12_18_120000_create_page_views_table.rs`, named by the time, so
migrations run in the order you make them. Write the table in it:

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

Restart the server: it runs the migration as it opens the file.

## Record a view

In `src/stats.rs`, a row type and a function that appends one row:

```rust
use laravel::time::Timestamp;
use laravel_duckdb as duck;

#[derive(duck::IntoRow)]
pub struct PageView {
    pub path: String,
    pub status: Option<i32>,
    pub viewed_at: Timestamp,
}

pub async fn record(path: String, status: i32) -> duck::Result<()> {
    let view = PageView {
        path,
        status: Some(status),
        viewed_at: laravel::now().timestamp(),
    };

    duck::append("page_views", [view]).await
}
```

Call `stats::record` from a handler, a middleware or a listener. `duck::append` doesn't wait for
the disk: it queues the row, and DuckDB writes the queued rows in one batch every second. That's
why it can run on every request. [Appends](../guide/appends.md) says more.

## Read the top pages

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

`{since}` binds the variable `since` as a value. `.heavy()` runs the query on threads kept for
reports, so it never holds up the quick reads pages wait for. `select_as` maps each row into
`TopPage` by column name.

A view shows in the top pages once its batch is written, within a second. `duck::flush().await?`
waits for that, such as in a test.

## Errors you may meet

- ``the DuckDB migration `2026_12_18_120000_create_page_views_table` failed: ...``: its SQL
  failed, so the file didn't open, and every query returns this error until the migration is
  fixed. The server tries again every minute.
- `Catalog Error: Table with name page_views does not exist!`: the migration hasn't run, such as
  when the server wasn't restarted.
- ``1 row appended to DuckDB was lost: Table '"".main.page_views' could not be found``: an
  appended row whose table is missing is lost. It's logged, and the next `duck::flush` returns it.
- ``the DuckDB column `views` can't be read: a VARCHAR doesn't read as i64``: a column doesn't
  match its field's type, or is missing.
