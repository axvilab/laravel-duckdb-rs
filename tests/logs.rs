//! On its own binary: it installs a global log collector, since DuckDB's threads log too.

mod common;

use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, Error};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

laravel_duckdb::migrations!(fn failing = "tests/fixtures/duckdb/failing");

/// Whether the `failing` migration fails: here, always.
static TOTALS_FAIL: AtomicBool = AtomicBool::new(true);

/// Every event logged in this process, as `LEVEL field=value ...`.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> Layer<S> for Lines {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        let mut line = format!("{} ", event.metadata().level());
        event.record(&mut LineVisitor(&mut line));
        self.0.lock().unwrap().push(line);
    }
}

struct LineVisitor<'a>(&'a mut String);

impl Visit for LineVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

/// The lines logged so far that contain `text`.
fn logged(text: &str) -> Vec<String> {
    static LINES: OnceLock<Lines> = OnceLock::new();
    let lines = LINES.get_or_init(|| {
        let lines = Lines::default();
        tracing::subscriber::set_global_default(Registry::default().with(lines.clone())).unwrap();
        lines
    });

    lines
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains(text))
        .cloned()
        .collect()
}

#[laravel::test]
async fn a_held_file_is_logged_once_not_on_every_try() {
    logged("");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.duckdb");
    let holder = common::file(&path);
    let server = common::file(&path);
    holder.scope(async || duck::is_owner().await).await.unwrap();

    let tries = [
        server.tick("duckdb-open").await,
        server.tick("duckdb-open").await,
        server.tick("duckdb-open").await,
    ];
    let while_held = logged("held.duckdb");
    holder.scope(async || duck::close().await).await.unwrap();
    server.tick("duckdb-open").await.unwrap();
    let opened = logged("opened the connection that failed to open before");

    assert!(
        tries.iter().all(Result::is_ok),
        "a held file isn't an error of the tick: {tries:?}"
    );
    assert_eq!(while_held.len(), 1, "{while_held:?}");
    assert!(while_held[0].starts_with("WARN"), "{while_held:?}");
    assert!(while_held[0].contains("open in another process"), "{while_held:?}");
    assert_eq!(opened.len(), 1, "{opened:?}");
    server.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn a_failing_migration_is_logged_once_not_on_every_try() {
    logged("");
    let server = common::configure_with([("DUCKDB_PATH", ":memory:")], |duck| {
        duck.migrations(failing());
    })
    .create();

    let tries = [
        server.tick("duckdb-open").await,
        server.tick("duckdb-open").await,
        server.tick("duckdb-open").await,
    ];
    let failed = logged("the totals are broken");

    assert!(tries.iter().all(Result::is_ok), "{tries:?}");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].starts_with("ERROR"), "{failed:?}");
    assert!(failed[0].contains("tries again every"), "{failed:?}");
}

fn short_shutdown() -> Application {
    common::with_default(ConnectionConfig::memory().flush_every(Duration::from_hours(1)))
        .with_config(|config, _| config.server.shutdown_timeout = Duration::from_millis(300).into())
        .create()
}

#[laravel::test(app = short_shutdown)]
async fn closing_gives_up_at_the_shutdown_timeout_and_logs_what_it_dropped() {
    logged("");
    duck::query!("CREATE TABLE visits (path VARCHAR)")
        .statement()
        .await
        .unwrap();
    let busy = common::slow_write().statement();
    let queued_write = duck::query!("INSERT INTO visits VALUES ('/write')").execute();
    let close = async {
        // The slow write holds the writer; what comes after it waits in the queue.
        tokio::time::sleep(Duration::from_millis(200)).await;
        duck::append("visits", [("/a",), ("/b",)]).await.unwrap();
        let started = Instant::now();
        (duck::close().await, started.elapsed())
    };

    let (busy, queued_write, (closed, took)) = tokio::join!(busy, queued_write, close);
    let dropped = logged("still queued were dropped");

    assert_eq!(closed, Err(Error::Timeout(Duration::from_millis(300))));
    assert!(took < Duration::from_secs(3), "closing took {took:?}");
    assert_eq!(busy, Err(Error::Cancelled));
    assert_eq!(queued_write, Err(Error::Closed));
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert!(dropped[0].contains("rows=2 writes=1"), "{dropped:?}");
}

#[laravel::test(app = common::memory)]
async fn lost_rows_are_logged_once_per_flush() {
    logged("");

    duck::append("nowhere_to_log", [(1,), (2,)]).await.unwrap();
    duck::append("nowhere_to_log", [(3,)]).await.unwrap();
    let _ = duck::flush().await;
    let lost = logged("nowhere_to_log");

    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(lost[0].starts_with("ERROR"), "{lost:?}");
    assert!(lost[0].contains("rows=3"), "{lost:?}");
}
