mod common;

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDbConfig, Error};

#[derive(Debug, Clone, PartialEq, duck::FromRow, duck::IntoRow)]
struct Visit {
    path: String,
    #[db(rename = "status_code")]
    status: Option<i32>,
}

fn visit(n: usize) -> Visit {
    Visit {
        path: format!("/{n}"),
        status: Some(200),
    }
}

fn rows(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).unwrap()
}

/// Appended rows are written only on `flush`, unless a test says otherwise.
fn on_flush_only() -> ConnectionConfig {
    ConnectionConfig::memory().flush_every(Duration::from_hours(1))
}

fn waiting() -> Application {
    common::with_default(on_flush_only()).create()
}

fn every_hundred_rows() -> Application {
    common::with_default(on_flush_only().flush_rows(rows(100))).create()
}

fn every_200_milliseconds() -> Application {
    common::with_default(ConnectionConfig::memory().flush_every(Duration::from_millis(200))).create()
}

fn queue_of_ten() -> Application {
    common::with_default(on_flush_only().queue_rows(rows(10))).create()
}

async fn visits() {
    duck::query!("CREATE TABLE visits (id INTEGER DEFAULT 7, path VARCHAR, status_code INTEGER)")
        .statement()
        .await
        .unwrap();
}

async fn count() -> i64 {
    duck::query!("SELECT count(*) FROM visits")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap()
}

/// Waits up to five seconds for `expected` rows.
async fn eventually(expected: i64) -> i64 {
    let started = Instant::now();
    loop {
        let seen = count().await;
        if seen == expected || started.elapsed() > Duration::from_secs(5) {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[laravel::test(app = waiting)]
async fn appended_rows_are_seen_after_a_flush() {
    visits().await;

    duck::append("visits", (0..3).map(visit)).await.unwrap();
    let before = count().await;
    duck::flush().await.unwrap();
    let read = duck::query!("SELECT id, path, status_code FROM visits ORDER BY path")
        .select_as::<(i32, String, Option<i32>)>()
        .await
        .unwrap();

    assert_eq!(before, 0, "the rows wait for the flush");
    assert_eq!(
        read,
        [
            (7, "/0".to_owned(), Some(200)),
            (7, "/1".to_owned(), Some(200)),
            (7, "/2".to_owned(), Some(200)),
        ],
        "columns the struct doesn't name get their default"
    );
}

#[laravel::test(app = every_hundred_rows)]
async fn rows_are_written_once_flush_rows_of_them_wait() {
    visits().await;

    duck::append("visits", (0..99).map(visit)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let below = count().await;
    duck::append("visits", [visit(99)]).await.unwrap();

    assert_eq!(below, 0);
    assert_eq!(eventually(100).await, 100);
}

#[laravel::test(app = every_200_milliseconds)]
async fn rows_are_written_once_flush_every_passes() {
    visits().await;
    let started = Instant::now();

    duck::append("visits", [visit(1)]).await.unwrap();
    let at_once = count().await;
    let later = eventually(1).await;

    assert_eq!(at_once, 0);
    assert_eq!(later, 1);
    assert!(started.elapsed() >= Duration::from_millis(200));
}

#[laravel::test(app = waiting)]
async fn a_write_sees_the_rows_appended_before_it() {
    visits().await;

    duck::append("visits", (0..5).map(visit)).await.unwrap();
    let deleted = duck::query!("DELETE FROM visits WHERE status_code = 200")
        .execute()
        .await
        .unwrap();

    assert_eq!(deleted, 5);
}

#[laravel::test(app = waiting)]
async fn a_table_can_change_between_appends() {
    visits().await;
    duck::append("visits", [visit(1)]).await.unwrap();

    duck::query!("ALTER TABLE visits ADD COLUMN referrer VARCHAR")
        .statement()
        .await
        .unwrap();
    duck::append("visits", [visit(2)]).await.unwrap();
    duck::query!("DROP TABLE visits").statement().await.unwrap();
    visits().await;
    duck::append("visits", [visit(3)]).await.unwrap();
    duck::flush().await.unwrap();

    let paths = duck::query!("SELECT path FROM visits")
        .select_as::<String>()
        .await
        .unwrap();
    assert_eq!(paths, ["/3"]);
}

#[laravel::test(app = waiting)]
async fn tuples_and_references_append_by_position() {
    visits().await;
    let borrowed = vec![visit(1), visit(2)];

    duck::append("visits", &borrowed).await.unwrap();
    duck::append("visits", [(9, "/tuple", None::<i32>)]).await.unwrap();
    duck::append("visits", Vec::<Visit>::new()).await.unwrap();
    duck::flush().await.unwrap();

    let tuple = duck::query!("SELECT id, status_code FROM visits WHERE path = '/tuple'")
        .select_one_as::<(i32, Option<i32>)>()
        .await
        .unwrap();
    assert_eq!(count().await, 3);
    assert_eq!(tuple, Some((9, None)));
}

#[laravel::test(app = waiting)]
async fn rows_duckdb_refuses_are_reported_by_the_next_flush() {
    visits().await;

    duck::append("nowhere", [visit(1), visit(2)]).await.unwrap();
    duck::append("visits", [(1, "/a", "not a number")]).await.unwrap();
    let lost = duck::flush().await.unwrap_err();
    let next = duck::flush().await;

    assert!(
        matches!(lost, Error::Query(ref message) if message.contains("3 rows") && message.contains("nowhere")),
        "{lost}"
    );
    assert_eq!(next, Ok(()));
}

#[laravel::test(app = queue_of_ten)]
async fn a_full_queue_refuses_the_whole_batch() {
    visits().await;
    let busy = common::slow_write().statement();
    let appends = async {
        // The slow write holds the writer, so appended rows stay in the queue.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let too_many = duck::append("visits", (0..11).map(visit)).await;
        let fits = duck::append("visits", (0..10).map(visit)).await;
        let one_more = duck::append("visits", [visit(10)]).await;
        (too_many, fits, one_more)
    };

    let (too_many, fits, one_more) = tokio::select! {
        _ = busy => panic!("the slow write finished"),
        results = appends => results,
    };
    duck::flush().await.unwrap();

    assert_eq!(too_many, Err(Error::QueueFull { capacity: 10 }));
    assert_eq!(fits, Ok(()));
    assert_eq!(one_more, Err(Error::QueueFull { capacity: 10 }));
    assert_eq!(count().await, 10, "the queue empties as the writer catches up");
    assert_eq!(duck::append("visits", [visit(11)]).await, Ok(()));
}

fn with_archive() -> Application {
    common::with_default(on_flush_only())
        .with_config(|config, _| {
            config
                .section_mut::<DuckDbConfig>()
                .add_connection("archive", on_flush_only());
        })
        .create()
}

#[laravel::test(app = with_archive)]
async fn named_connections_append_and_flush_their_own_rows() {
    let archive = duck::connection("archive").unwrap();
    duck::query!(
        archive.clone(),
        "CREATE TABLE visits (path VARCHAR, status_code INTEGER)"
    )
    .statement()
    .await
    .unwrap();

    archive.append("visits", [visit(1)]).await.unwrap();
    archive.flush().await.unwrap();

    let archived = duck::query!(archive, "SELECT count(*) FROM visits")
        .scalar::<i64>()
        .await
        .unwrap();
    assert_eq!(archived, Some(1));
}

#[laravel::test]
async fn stopping_writes_the_appended_rows_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("visits.duckdb");
    let app = common::with_default(ConnectionConfig::file(&path).flush_every(Duration::from_hours(1))).create();

    app.scope(async || {
        visits().await;
        duck::append("visits", (0..1000).map(visit)).await.unwrap();
    })
    .await;
    app.tick("duckdb-close").await.unwrap();
    let reopened = common::file(&path);
    let rows = reopened.scope(async || count().await).await;

    assert_eq!(rows, 1000);
    reopened.scope(async || duck::close().await).await.unwrap();
}
