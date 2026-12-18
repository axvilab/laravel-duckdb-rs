mod common;

use std::time::{Duration, Instant};

use common::slow;
use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, Error};

/// One quick reader and one heavy reader, so a busy thread shows.
fn one_reader_each() -> Application {
    common::configure([
        ("DUCKDB_PATH", ":memory:"),
        ("DUCKDB_READERS", "1"),
        ("DUCKDB_HEAVY_READERS", "1"),
    ])
    .create()
}

fn with_timeout() -> Application {
    common::configure([
        ("DUCKDB_PATH", ":memory:"),
        ("DUCKDB_READERS", "1"),
        ("DUCKDB_QUERY_TIMEOUT", "1"),
    ])
    .create()
}

async fn quick_answer() -> Option<i32> {
    duck::query!("SELECT 42").scalar::<i32>().await.unwrap()
}

#[laravel::test(app = one_reader_each)]
async fn dropping_a_query_cancels_it_and_frees_its_thread() {
    let started = Instant::now();
    let dropped = tokio::time::timeout(Duration::from_millis(300), slow().select()).await;

    // The only quick reader is free again, and its next query isn't hit by the interrupt.
    let answer = tokio::time::timeout(Duration::from_secs(10), quick_answer()).await;

    assert!(dropped.is_err(), "the slow query finished");
    assert_eq!(answer.ok(), Some(Some(42)));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[laravel::test(app = one_reader_each)]
async fn a_cancelled_query_does_not_fail_later_queries_on_its_thread() {
    for _ in 0..20 {
        let _ = tokio::time::timeout(
            Duration::from_millis(5),
            duck::query!("SELECT count(*) FROM range(3000000)").select(),
        )
        .await;
        let answer = duck::query!("SELECT 1").scalar::<i32>().await;
        assert_eq!(answer, Ok(Some(1)));
    }
}

#[laravel::test(app = one_reader_each)]
async fn a_heavy_query_does_not_hold_up_quick_reads() {
    let slow = slow().heavy().select();
    let quick = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = Instant::now();
        (quick_answer().await, started.elapsed())
    };

    tokio::select! {
        _ = slow => panic!("the slow query finished first"),
        (answer, took) = quick => {
            assert_eq!(answer, Some(42));
            assert!(took < Duration::from_secs(2), "the quick read waited {took:?}");
        }
    }
}

#[laravel::test(app = with_timeout)]
async fn the_query_timeout_cancels_a_long_query() {
    let started = Instant::now();

    let error = slow().select().await.unwrap_err();

    assert_eq!(error, Error::Timeout(Duration::from_secs(1)));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(quick_answer().await, Some(42));
}

#[laravel::test(app = one_reader_each)]
async fn closing_cancels_running_reads_and_refuses_new_ones() {
    let slow = slow().select();
    let close = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        duck::close().await
    };

    let (slow, closed) = tokio::join!(slow, close);
    let after = duck::query!("SELECT 1").select().await;

    assert_eq!(slow.unwrap_err(), Error::Cancelled);
    assert_eq!(closed, Ok(()));
    assert_eq!(after.unwrap_err(), Error::Closed);
}
