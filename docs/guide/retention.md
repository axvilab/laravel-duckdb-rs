---
title: Retention and compaction
summary: Delete old rows by rule in the server, and compact the DuckDB file to give their space back.
order: 6
---

# Retention and compaction

Analytics tables grow by the day. Retention rules delete their old rows in the server, and
compaction copies the file into a new one without the space those rows left. Both are registered
on the DuckDB builder:

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure().duckdb(|duck| {
        duck.migrations(duck_migrations())
            .retention(Retention::table("page_views").column("viewed_at").keep(90.days()))
            .retention(Retention::table("errors").keep(7.days()).every(10.minutes()))
            .compaction(1.week());
    })
}
```

with `use laravel::time::ToSpan;` and `use laravel_duckdb::{RegistersDuckDb, Retention};`.

## Retention

A rule deletes the rows of a table of the default connection whose time is older than `keep`, then
checkpoints, so the file reuses their space for new rows.

| Method | |
| --- | --- |
| `Retention::table("page_views")` | the table, or `schema.table` |
| `.column("viewed_at")` | the column that holds each row's time, a `TIMESTAMP`, `TIMESTAMPTZ` or `DATE`; `created_at` by default |
| `.keep(90.days())` | how old a row may get, as a span or a `Duration` |
| `.every(10.minutes())` | how often the rule runs; once an hour by default |

The server looks for due rules every minute, so an interval below a minute runs once a minute.
Rows whose time is NULL stay. A rule counts as run only when the file opened: while another
process holds it, the rule runs as soon as the server has it. A failing rule, such as one for a
missing table, is logged and doesn't stop the others.

## Compaction

Deleted rows leave space inside the file that new rows reuse, but the file doesn't shrink.
`.compaction(1.week())` copies the file into a new one without that space, once the file is a week
old; a compaction makes a new file, so the next one comes a week later. The copy is written next
to the file, synced, and renamed over it, so a crash leaves either the old file or the new one.

While it copies, writes wait and running queries are cancelled, so pick an interval long enough
that it happens rarely.

`duckdb:compact` compacts by hand, when no server holds the file:

```shell
laravel duckdb:compact
laravel duckdb:compact --connection=archive
```

It prints the size before and after.

## Why in the server

Both run in the server because the server owns the file: a scheduled command couldn't open it.
See [One process owns the file](one-process.md).

## Errors you may meet

- ``DuckDB retention of `errors` failed: ...`` in the log: the rule's table or column is missing,
  or its column isn't a time.
- `a DuckDB database in memory can't be compacted` and `a read-only DuckDB connection can't be
  compacted`, from `duckdb:compact`.
- `duck::Error::Locked` from `duckdb:compact`: the server holds the file and compacts it itself
  when `.compaction(..)` is set.
