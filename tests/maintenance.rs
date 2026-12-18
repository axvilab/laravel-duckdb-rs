mod common;
mod hold;

use std::path::Path;
use std::time::Duration;

use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_duckdb::{self as duck, RegistersDuckDb, Retention};

fn now() -> jiff::Timestamp {
    "2026-12-18T12:00:00Z".parse().unwrap()
}

/// A test application with the database in `path`, whose events keep 7 days.
fn retaining(path: &Path) -> Application {
    let app = common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
        duck.retention(Retention::table("events").keep(7.days())).retention(
            Retention::table("audit.visits")
                .column("seen_on")
                .keep(Duration::from_hours(48))
                .every(Duration::from_hours(6)),
        );
    })
    .create();
    app.travel_to(now());

    app
}

async fn events() -> i64 {
    duck::query!("SELECT count(*) FROM events")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap()
}

#[laravel::test]
async fn retention_deletes_old_rows_and_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = retaining(&path);
    app.scope(async || {
        duck::query!(
            "CREATE TABLE events (path VARCHAR, created_at TIMESTAMP);
             INSERT INTO events VALUES
                 ('/old', TIMESTAMP '2026-12-01 00:00:00'),
                 ('/edge', TIMESTAMP '2026-12-11 11:59:59'),
                 ('/new', TIMESTAMP '2026-12-11 12:00:01'),
                 ('/unknown', NULL);
             CREATE SCHEMA audit;
             CREATE TABLE audit.visits (seen_on DATE);
             INSERT INTO audit.visits VALUES (DATE '2026-12-15'), (DATE '2026-12-17');"
        )
        .unprepared()
        .await
    })
    .await
    .unwrap();

    app.tick("duckdb-retention").await.unwrap();
    let (events, visits, wal) = app
        .scope(async || {
            let paths = duck::query!("SELECT path FROM events ORDER BY path")
                .select()
                .await
                .unwrap()
                .iter()
                .map(|row| row.try_get::<String>("path").unwrap())
                .collect::<Vec<_>>();
            let visits = duck::query!("SELECT count(*) FROM audit.visits").scalar::<i64>().await;
            (paths, visits, wal_size(&path))
        })
        .await;

    assert_eq!(
        events,
        ["/new", "/unknown"],
        "rows older than 7 days are gone, NULLs stay"
    );
    assert_eq!(visits, Ok(Some(1)), "the second rule reads its own column");
    assert_eq!(wal, 0, "the retention checkpointed");
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn a_rule_runs_again_only_after_its_interval() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = retaining(&path);
    let insert_old = async || {
        duck::query!("INSERT INTO events VALUES ('/old', TIMESTAMP '2026-01-01 00:00:00')")
            .execute()
            .await
            .unwrap();
    };
    app.scope(async || {
        duck::query!(
            "CREATE TABLE events (path VARCHAR, created_at TIMESTAMP);
             CREATE SCHEMA audit;
             CREATE TABLE audit.visits (seen_on DATE);"
        )
        .unprepared()
        .await
    })
    .await
    .unwrap();

    app.scope(insert_old).await;
    app.tick("duckdb-retention").await.unwrap();
    app.scope(insert_old).await;
    app.tick("duckdb-retention").await.unwrap();
    let left = app.scope(async || events().await).await;

    assert_eq!(left, 1, "the second tick came before the hour was up");
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn a_rule_that_could_not_run_runs_as_soon_as_the_file_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let mut holder = hold::hold(&path);
    let app = retaining(&path);

    let while_held = app.tick("duckdb-retention").await;
    drop(holder.stdin.take());
    holder.wait().unwrap();
    app.scope(async || {
        duck::query!(
            "CREATE TABLE events (path VARCHAR, created_at TIMESTAMP);
             INSERT INTO events VALUES ('/old', TIMESTAMP '2026-01-01 00:00:00');
             CREATE SCHEMA audit;
             CREATE TABLE audit.visits (seen_on DATE);"
        )
        .unprepared()
        .await
    })
    .await
    .unwrap();
    app.tick("duckdb-retention").await.unwrap();
    let left = app.scope(async || events().await).await;

    assert!(while_held.is_ok(), "{while_held:?}");
    assert_eq!(left, 0, "the tick while the file was held didn't count as a run");
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn a_failing_rule_does_not_stop_the_others() {
    let app = common::configure_with([("DUCKDB_PATH", ":memory:")], |duck| {
        duck.retention(Retention::table("missing").keep(1.day()))
            .retention(Retention::table("events").keep(1.day()));
    })
    .create();
    app.travel_to(now());
    app.scope(async || {
        duck::query!(
            "CREATE TABLE events (created_at TIMESTAMP);
             INSERT INTO events VALUES (TIMESTAMP '2026-01-01 00:00:00');"
        )
        .unprepared()
        .await
    })
    .await
    .unwrap();

    let ticked = app.tick("duckdb-retention").await;
    let left = app.scope(async || events().await).await;

    assert!(ticked.is_ok(), "{ticked:?}");
    assert_eq!(left, 0);
}

fn wal_size(path: &Path) -> u64 {
    let mut wal = path.as_os_str().to_owned();
    wal.push(".wal");
    std::fs::metadata(wal).map_or(0, |metadata| metadata.len())
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

/// Fills `t` with many rows, deletes most of them and checkpoints: the file keeps the space.
async fn fill_and_delete() -> duck::Result<()> {
    duck::query!(
        "CREATE SEQUENCE ids START 1;
         CREATE TABLE t (id BIGINT DEFAULT nextval('ids'), payload VARCHAR);
         INSERT INTO t (payload) SELECT repeat(md5(range::VARCHAR), 4) FROM range(300000);
         CREATE VIEW kept AS SELECT count(*) AS n FROM t;
         CREATE MACRO twice(x) AS x * 2;
         DELETE FROM t WHERE id > 1000;
         CHECKPOINT;"
    )
    .unprepared()
    .await
}

/// What a compaction must keep: the rows, the view, the macro and the sequence's next value.
async fn kept() -> (i64, i64, i64) {
    let row = duck::query!("SELECT (SELECT n FROM kept) AS n, twice(21) AS twice, nextval('ids') AS next")
        .select_one()
        .await
        .unwrap()
        .unwrap();

    (
        row.try_get("n").unwrap(),
        row.try_get("twice").unwrap(),
        row.try_get("next").unwrap(),
    )
}

#[laravel::test]
async fn compact_shrinks_the_file_and_keeps_everything() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = common::file(&path);
    app.scope(fill_and_delete).await.unwrap();
    let before = file_size(&path);

    let result = app.command("duckdb:compact").await;
    let after = file_size(&path);
    let kept = app.scope(kept).await;

    result
        .assert_successful()
        .assert_error_output_contains("Compacted from");
    assert!(after * 4 < before, "the file shrank from {before} to {after} bytes");
    assert_eq!(kept, (1000, 42, 300_001));
    assert!(!dir.path().join("app.duckdb.compacting").exists(), "no copy is left");
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn compaction_runs_in_the_server_when_it_is_due() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let due = common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
        duck.compaction(Duration::from_millis(1));
    })
    .create();
    due.scope(fill_and_delete).await.unwrap();
    let before = file_size(&path);

    tokio::time::sleep(Duration::from_millis(10)).await;
    due.tick("duckdb-compaction").await.unwrap();
    let after = file_size(&path);
    let kept = due.scope(kept).await;
    due.scope(async || duck::close().await).await.unwrap();

    let not_due = common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
        duck.compaction(1.day());
    })
    .create();
    let made = std::fs::metadata(&path).unwrap().created().unwrap();
    not_due.tick("duckdb-compaction").await.unwrap();
    let made_after = std::fs::metadata(&path).unwrap().created().unwrap();

    assert!(after * 4 < before, "the file shrank from {before} to {after} bytes");
    assert_eq!(kept, (1000, 42, 300_001));
    assert_eq!(made, made_after, "a file made just now isn't due");
    not_due.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn queries_wait_for_a_compaction_and_then_read_the_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
        duck.compaction(Duration::from_millis(1));
    })
    .create();
    app.scope(fill_and_delete).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;

    let read = app.scope(async || {
        tokio::time::sleep(Duration::from_millis(5)).await;
        duck::query!("SELECT count(*) FROM t").scalar::<i64>().await
    });
    let (ticked, counted) = tokio::join!(app.tick("duckdb-compaction"), read);

    assert!(ticked.is_ok(), "{ticked:?}");
    assert_eq!(counted, Ok(Some(1000)));
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn compact_names_the_process_that_holds_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.duckdb");
    let mut holder = hold::hold(&path);
    let app = common::file(&path);

    let result = app.command("duckdb:compact").await;
    drop(holder.stdin.take());
    holder.wait().unwrap();

    result
        .assert_exit_code(1)
        .assert_error_output_contains(&format!("is open in another process (PID {})", holder.id()))
        .assert_error_output_contains("The server compacts the file itself");
}

#[laravel::test]
async fn a_database_in_memory_is_not_compacted() {
    let app = common::memory();

    app.command("duckdb:compact")
        .await
        .assert_failed()
        .assert_error_output_contains("in memory can't be compacted");
}

#[laravel::test]
async fn calling_duckdb_twice_adds_to_the_first_call() {
    let app = common::configure([("DUCKDB_PATH", ":memory:")])
        .duckdb(|duck| {
            duck.retention(Retention::table("events").keep(1.day()));
        })
        .create();
    app.travel_to(now());

    let booted = app.boot().await;
    app.scope(async || {
        duck::query!(
            "CREATE TABLE events (created_at TIMESTAMP);
             INSERT INTO events VALUES (TIMESTAMP '2026-01-01 00:00:00');"
        )
        .unprepared()
        .await
    })
    .await
    .unwrap();
    app.tick("duckdb-retention").await.unwrap();
    let left = app.scope(async || events().await).await;

    assert!(booted.is_ok(), "{booted:?}");
    assert_eq!(left, 0, "the second call's rule runs");
}
