mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDbConfig, Error};

async fn accounts() {
    duck::query!("CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER)")
        .statement()
        .await
        .unwrap();
    duck::query!("INSERT INTO accounts VALUES (1, 100), (2, 0)")
        .execute()
        .await
        .unwrap();
}

async fn balances() -> Vec<i32> {
    duck::query!("SELECT balance FROM accounts ORDER BY id")
        .select_as::<i32>()
        .await
        .unwrap()
}

/// The `duck::Error` inside a `laravel::Error`.
fn duck_error(error: &laravel::Error) -> Option<&Error> {
    error.downcast_ref::<Error>()
}

#[laravel::test(app = common::memory)]
async fn a_transaction_commits_and_returns_the_callbacks_value() {
    accounts().await;

    let moved = duck::transaction(async |tx| {
        let amount = 25;
        duck::query!(tx, "UPDATE accounts SET balance = balance - {amount} WHERE id = 1")
            .execute()
            .await?;
        duck::query!(tx, "UPDATE accounts SET balance = balance + {amount} WHERE id = 2")
            .execute()
            .await?;
        let inside = duck::query!(tx, "SELECT balance FROM accounts WHERE id = 2")
            .scalar::<i32>()
            .await?;
        Ok((amount, inside))
    })
    .await
    .unwrap();

    assert_eq!(moved, (25, Some(25)), "a read in the transaction sees its writes");
    assert_eq!(balances().await, [75, 25]);
}

#[laravel::test(app = common::memory)]
async fn an_error_rolls_the_transaction_back_and_comes_back() {
    accounts().await;

    let error = duck::transaction(async |tx| {
        duck::query!(tx, "UPDATE accounts SET balance = 0").execute().await?;
        duck::query!(tx, "SELECT * FROM nowhere").select().await?;
        Ok(())
    })
    .await
    .unwrap_err();

    assert!(
        matches!(duck_error(&error), Some(Error::Query(message)) if message.contains("nowhere")),
        "{error}"
    );
    assert_eq!(balances().await, [100, 0]);
}

#[laravel::test(app = common::memory)]
async fn queries_that_do_not_take_the_transaction_join_it() {
    accounts().await;

    let result: laravel::Result<()> = duck::transaction(async |_tx| {
        duck::query!("UPDATE accounts SET balance = 1").execute().await?;
        let seen = duck::query!("SELECT sum(balance) FROM accounts")
            .scalar::<i64>()
            .await?;
        assert_eq!(seen, Some(2), "a joined read sees the transaction's writes");
        Err(laravel::Error::msg("undo"))
    })
    .await;

    assert!(result.is_err());
    assert_eq!(balances().await, [100, 0], "the joined write rolled back with it");
}

#[laravel::test(app = common::memory)]
async fn other_readers_see_the_data_as_it_was_until_the_commit(app: Application) {
    accounts().await;

    duck::transaction(async |tx| {
        duck::query!(tx, "UPDATE accounts SET balance = 0").execute().await?;
        let outside = tokio::spawn(async move { app.scope(async || balances().await).await })
            .await
            .unwrap();
        assert_eq!(outside, [100, 0]);
        Ok(())
    })
    .await
    .unwrap();

    assert_eq!(balances().await, [0, 0]);
}

#[laravel::test(app = common::memory)]
async fn a_transaction_cannot_nest() {
    let error = duck::transaction(async |_tx| duck::transaction(async |_inner| Ok(())).await)
        .await
        .unwrap_err();

    assert_eq!(duck_error(&error), Some(&Error::NestedTransaction));
}

#[laravel::test(app = common::memory)]
async fn flush_inside_a_transaction_fails_and_appends_wait_for_its_end() {
    accounts().await;

    let flushed = duck::transaction(async |_tx| {
        duck::append("accounts", [(3, 7)]).await?;
        Ok(duck::flush().await)
    })
    .await
    .unwrap();
    duck::flush().await.unwrap();

    assert!(
        matches!(flushed, Err(Error::Query(ref message)) if message.contains("transaction")),
        "{flushed:?}"
    );
    assert_eq!(balances().await, [100, 0, 7]);
}

#[laravel::test(app = common::memory)]
async fn a_dropped_transaction_rolls_back_and_frees_the_writer() {
    accounts().await;

    let dropped = tokio::time::timeout(
        Duration::from_millis(300),
        duck::transaction(async |tx| {
            duck::query!(tx, "UPDATE accounts SET balance = 0").execute().await?;
            std::future::pending::<()>().await;
            Ok(())
        }),
    )
    .await;
    let written = duck::query!("UPDATE accounts SET balance = balance + 1 WHERE id = 2")
        .execute()
        .await;

    assert!(dropped.is_err());
    assert_eq!(written, Ok(1));
    assert_eq!(balances().await, [100, 1]);
}

/// Changes account 1 from another task, outside the transaction: run as a read, the write goes
/// to a reader's connection rather than wait for the writer, and DuckDB refuses it while the
/// transaction holds the row.
async fn change_from_outside(app: Application) -> duck::Result<()> {
    tokio::spawn(async move {
        app.scope(async || {
            duck::query!("UPDATE accounts SET balance = -1 WHERE id = 1")
                .select()
                .await
                .map(drop)
        })
        .await
    })
    .await
    .unwrap()
}

#[laravel::test(app = common::memory)]
async fn a_write_write_conflict_is_a_typed_error(app: Application) {
    accounts().await;

    let outside = duck::transaction(async |tx| {
        duck::query!(tx, "UPDATE accounts SET balance = 50 WHERE id = 1")
            .execute()
            .await?;
        Ok(change_from_outside(app).await)
    })
    .await
    .unwrap();

    assert!(matches!(outside, Err(Error::Conflict(_))), "{outside:?}");
    assert_eq!(balances().await, [50, 0]);
}

#[laravel::test(app = common::memory)]
async fn a_conflict_runs_the_transaction_again(app: Application) {
    accounts().await;
    let attempts = Arc::new(AtomicU32::new(0));

    let counted = Arc::clone(&attempts);
    let result = duck::transaction_with_attempts(3, async move |tx| {
        let attempt = counted.fetch_add(1, Ordering::SeqCst) + 1;
        duck::query!(tx, "UPDATE accounts SET balance = balance - 10 WHERE id = 1")
            .execute()
            .await?;
        if attempt == 1 {
            change_from_outside(app.clone()).await?;
        }
        Ok(attempt)
    })
    .await;

    assert_eq!(result.unwrap(), 2);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(balances().await, [90, 0], "the first attempt rolled back");
}

#[laravel::test(app = common::memory)]
async fn other_errors_and_the_last_attempt_are_not_retried() {
    let attempts = Arc::new(AtomicU32::new(0));

    let counted = Arc::clone(&attempts);
    let failed = duck::transaction_with_attempts(3, async move |_tx| -> laravel::Result<()> {
        counted.fetch_add(1, Ordering::SeqCst);
        Err(laravel::Error::msg("not a conflict"))
    })
    .await;
    let counted = Arc::clone(&attempts);
    let conflicts = duck::transaction_with_attempts(2, async move |_tx| -> laravel::Result<()> {
        counted.fetch_add(1, Ordering::SeqCst);
        Err(Error::Conflict("Conflict on update!".into()).into())
    })
    .await;
    let none = duck::transaction_with_attempts(0, async |_tx| Ok(())).await;

    assert!(failed.is_err());
    assert!(matches!(
        conflicts.as_ref().map_err(duck_error),
        Err(Some(Error::Conflict(_)))
    ));
    assert_eq!(attempts.load(Ordering::SeqCst), 1 + 2);
    assert!(none.unwrap_err().to_string().contains("at least 1 attempt"));
}

fn with_archive() -> Application {
    common::configure([("DUCKDB_PATH", ":memory:")])
        .with_config(|config, _| {
            config
                .section_mut::<DuckDbConfig>()
                .add_connection("archive", ConnectionConfig::memory());
        })
        .create()
}

#[laravel::test(app = with_archive)]
async fn a_named_connection_runs_its_own_transactions() {
    let archive = duck::connection("archive").unwrap();
    duck::query!(archive.clone(), "CREATE TABLE t (x INTEGER)")
        .statement()
        .await
        .unwrap();

    archive
        .transaction(async |tx| {
            duck::query!(tx, "INSERT INTO t VALUES (1)").execute().await?;
            // A transaction on another connection may run inside this one.
            duck::transaction(async |_default| Ok(())).await
        })
        .await
        .unwrap();

    let rows = duck::query!(archive, "SELECT count(*) FROM t")
        .scalar::<i64>()
        .await
        .unwrap();
    assert_eq!(rows, Some(1));
}

fn assert_send<T: Send>(_: T) {}

/// Handlers need futures that can move between threads.
#[test]
fn transactions_appends_and_flushes_can_run_in_handlers() {
    assert_send(duck::transaction(async |tx| {
        duck::query!(tx, "SELECT 1").execute().await?;
        Ok(())
    }));
    assert_send(duck::transaction_with_attempts(2, async |tx| {
        duck::query!(tx, "SELECT 1").select().await?;
        duck::query!("SELECT 1").select().await?;
        Ok(())
    }));
    assert_send(duck::append("t", [(1, "a")]));
    assert_send(duck::flush());
}
