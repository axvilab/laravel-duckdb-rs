---
title: Appends
summary: Insert many rows fast with duck::append, which queues them and writes them in batches through DuckDB's appender.
order: 2
---

# Appends

`duck::append` queues rows for a table and returns at once; the writer thread writes the queued
rows in batches through DuckDB's appender, much faster than one `INSERT` per row. It's made for
what you record on every request: page views, events, measurements.

## Append rows

`#[derive(duck::IntoRow)]` writes each field into the column of the same name, with the same
`#[db(rename = "..")]` and `#[db(json)]` as `FromRow`. Columns the struct doesn't name get their
default, or NULL. Here `views` is a `Vec` of the `PageView` of
[Your first query](../start/first-query.md):

```rust
duck::append("page_views", views).await?;
duck::flush().await?;
```

`duck::append` takes anything iterable: a `Vec`, an array, an iterator. `duck::flush` waits until
every row appended before it is written, so reads see them; without it, they show within
`DUCKDB_FLUSH_EVERY`. A write query or a transaction writes the appended rows first, so it always
sees them.

A tuple fills every column of the table, in the table's order, here a `laravel::time::civil::Date`
and a count:

```rust
duck::append("daily_views", [(day, 120_i64)]).await?;
```

A named connection has the same method:

```rust
duck::connection("archive")?.append("page_views", views).await?;
```

## When rows are written

| Variable | Default | |
| --- | --- | --- |
| `DUCKDB_FLUSH_EVERY` | `1` | seconds an appended row may wait in memory; `0` writes each batch as it comes |
| `DUCKDB_FLUSH_ROWS` | `10000` | rows that are written at once, without waiting |
| `DUCKDB_QUEUE_ROWS` | `100000` | rows that may wait for the writer |

The same in code, for a connection of its own:

```rust
pub fn settings() -> ConnectionConfig {
    ConnectionConfig::file("storage/app/analytics.duckdb")
        .flush_every(Duration::from_millis(250))
        .flush_rows(NonZeroUsize::new(50_000).unwrap())
        .queue_rows(NonZeroUsize::new(500_000).unwrap())
}
```

## What can be lost

On a crash, the rows not written yet are lost: those of the last `DUCKDB_FLUSH_EVERY`, and those in
the queue. When the server stops normally, it writes them all and checkpoints the file, within its
`SERVER_SHUTDOWN_TIMEOUT`; what's still queued after that is dropped and logged.

Appended rows aren't part of a transaction: one that's running when they're appended doesn't roll
them back. They're written after it ends.

## Errors you may meet

- `duck::Error::QueueFull`: `DUCKDB_QUEUE_ROWS` rows wait already, because the writer is behind.
  None of the batch was queued; the request doesn't wait. Drop the rows, or try again later.
- ``3 rows appended to DuckDB were lost: ...``: DuckDB refused a row, such as one for a missing
  table or with a value of the wrong type, and its batch with it. The loss is logged, and the next
  `duck::flush` returns it as `duck::Error::Query`.
- `duck::Error::Query` from `duck::append` itself: a value didn't encode, such as JSON that doesn't
  serialize.
- `duck::flush` inside a transaction on the same connection fails: the transaction holds the
  writer until it ends.
