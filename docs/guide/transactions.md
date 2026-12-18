---
title: Transactions
summary: Run several DuckDB writes together with duck::transaction, and again on a conflict with duck::transaction_with_attempts.
order: 3
---

# Transactions

`duck::transaction` runs a callback in a transaction, in the shape of Laravel Rust's
`db::transaction`: it commits when the callback returns `Ok`, rolls back when it returns an error,
and returns the callback's value. Here it rebuilds one `day`, a `laravel::time::civil::Date`, of
the daily views:

```rust
let rebuilt = duck::transaction(async |tx| {
    duck::query!(tx, "DELETE FROM daily_views WHERE day = {day}").execute().await?;
    let rows = duck::query!(
        tx,
        "INSERT INTO daily_views SELECT {day}, count(*) FROM page_views WHERE CAST(viewed_at AS DATE) = {day}"
    )
    .execute()
    .await?;
    Ok(rows)
})
.await?;
```

`tx` as the first argument of `duck::query!` runs the query in the transaction. A query in the
callback without it, on the same connection, joins the transaction too, such as one inside a
function the callback calls.

## How it runs

The transaction runs on the writer, once the writes queued before it are done and the rows appended
before it are written. Other writes wait until it ends; reads go on, and see the data as it was
before it. Begin and end transactions with these functions, not with `BEGIN` or `COMMIT` in SQL.

A named connection has the same method: `duck::connection("archive")?.transaction(async |tx| ..)`.

## Run it again on a conflict

DuckDB refuses a change to rows another transaction changed and hasn't committed yet, with
`duck::Error::Conflict`. Running the transaction again usually succeeds;
`duck::transaction_with_attempts` does that by itself:

```rust
duck::transaction_with_attempts(3, async |tx| {
    duck::query!(tx, "UPDATE daily_views SET views = views + 1 WHERE day = {day}").execute().await?;
    Ok(())
})
.await?;
```

The count includes the first attempt. The callback runs from the start each time, so it must be
`Clone`; an error that isn't a conflict ends it at once.

## Errors you may meet

- `duck::Error::NestedTransaction`: a transaction started inside another on the same connection.
  DuckDB has no savepoints, so transactions don't nest; run the inner work in the outer
  transaction.
- `duck::Error::Conflict`: another transaction changed the same rows; use
  `transaction_with_attempts`.
- `a transaction needs at least 1 attempt`: `transaction_with_attempts(0, ..)`.
- The callback's own error, after the rollback.
