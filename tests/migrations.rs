mod common;
mod hold;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, DuckDbRegistrar, Error, Migrations, RegistersDuckDb};

const CREATE_EVENTS: &str = "2026_01_01_000000_create_events_table";
const CREATE_DAILY: &str = "2026_01_02_000000_create_daily_view";
const CREATE_TOTALS: &str = "2026_02_01_000000_create_totals_table";
const CREATE_REPORTS: &str = "2026_03_01_000000_create_reports_table";

duck::migrations!(fn events = "tests/fixtures/duckdb/events");
duck::migrations!(fn later = "tests/fixtures/duckdb/later");
duck::migrations!(fn failing = "tests/fixtures/duckdb/failing");
duck::migrations!(fn generated = "tests/fixtures/duckdb/generated");

/// Whether the `failing` migration fails. Only one test registers it.
static TOTALS_FAIL: AtomicBool = AtomicBool::new(true);

/// A test application with the database in `path`, or in memory, and these migrations.
fn app(path: Option<&Path>, sets: Vec<Migrations>) -> Application {
    let path = path.map_or(":memory:", |path| path.to_str().expect("the path is UTF-8"));

    common::configure_with([("DUCKDB_PATH", path)], move |duck| {
        for set in sets {
            duck.migrations(set);
        }
    })
    .create()
}

/// The `duckdb_migrations` table's rows.
async fn recorded() -> duck::Result<Vec<(String, i64)>> {
    let rows = duck::query!("SELECT migration, batch FROM duckdb_migrations ORDER BY batch, migration")
        .select()
        .await?;

    rows.iter()
        .map(|row| Ok((row.try_get("migration")?, row.try_get("batch")?)))
        .collect()
}

/// Opens the application's default connection, which runs its migrations, and closes it.
async fn open_and_close(app: &Application) {
    app.scope(async || {
        assert_eq!(duck::is_owner().await, Ok(true));
        duck::close().await
    })
    .await
    .unwrap();
}

fn ran(rows: &[(&str, i64)]) -> Vec<(String, i64)> {
    rows.iter().map(|(name, batch)| ((*name).to_owned(), *batch)).collect()
}

/// The table row of `name` in `duckdb:migrate:status` output, its cells joined by spaces.
fn status_line(output: &str, name: &str) -> String {
    output
        .lines()
        .find(|line| line.contains(name))
        .map_or_else(String::new, |line| {
            line.split(|c: char| c == '│' || c == '┆' || c.is_whitespace())
                .filter(|cell| !cell.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
}

async fn has_table(name: &str) -> duck::Result<bool> {
    let count = duck::query!("SELECT count(*) FROM duckdb_tables() WHERE table_name = {name}")
        .scalar::<i64>()
        .await?;

    Ok(count == Some(1))
}

#[laravel::test]
async fn migrations_run_as_the_database_opens_before_the_first_query() {
    let app = app(None, vec![events()]);

    let (hits, rows) = app
        .scope(async || {
            let hits = duck::query!("SELECT hits FROM daily").scalar::<i64>().await;
            (hits, recorded().await)
        })
        .await;

    assert_eq!(
        hits,
        Ok(Some(1)),
        "the migrations created the table, its row and the view"
    );
    assert_eq!(rows, Ok(ran(&[(CREATE_EVENTS, 1), (CREATE_DAILY, 1)])));
}

#[laravel::test]
async fn the_open_tick_runs_the_migrations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let migrated = app(Some(&path), vec![events()]);

    migrated.tick("duckdb-open").await.unwrap();
    migrated.scope(async || duck::close().await).await.unwrap();
    let reader = common::file(&path);
    let rows = reader.scope(recorded).await;

    assert_eq!(rows, Ok(ran(&[(CREATE_EVENTS, 1), (CREATE_DAILY, 1)])));
    reader.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn migrations_run_once_and_each_run_is_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let first = app(Some(&path), vec![events()]);
    open_and_close(&first).await;
    let second = app(Some(&path), vec![events(), later()]);

    let (events, rows) = second
        .scope(async || {
            let events = duck::query!("SELECT count(*) FROM events").scalar::<i64>().await;
            (events, recorded().await)
        })
        .await;

    assert_eq!(events, Ok(Some(1)), "the events migration didn't run again");
    assert_eq!(
        rows,
        Ok(ran(&[(CREATE_EVENTS, 1), (CREATE_DAILY, 1), (CREATE_REPORTS, 2)]))
    );
    second.scope(async || duck::close().await).await.unwrap();
}

struct StatsServiceProvider;

impl ServiceProvider for StatsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.duckdb().migrations(events());
    }
}

#[laravel::test]
async fn migrations_run_in_name_order_whoever_registered_them() {
    let app = common::configure_with([("DUCKDB_PATH", ":memory:")], |duck| {
        duck.migrations(later());
    })
    .with_providers(|providers| {
        providers.add(StatsServiceProvider);
    })
    .create();

    let result = app.command("duckdb:migrate").await;

    result
        .assert_successful()
        .assert_error_output_contains("3 migrations ran.");
    let output = result.error_output();
    let order: Vec<_> = [CREATE_EVENTS, CREATE_DAILY, CREATE_REPORTS]
        .map(|name| output.find(&format!("Migrating `{name}`...")))
        .into_iter()
        .collect();
    assert!(order.iter().all(Option::is_some), "every migration ran: {output}");
    assert!(order.is_sorted(), "in name order: {output}");
}

#[laravel::test]
async fn migrate_says_when_nothing_is_pending() {
    let app = app(None, vec![events()]);

    app.command("duckdb:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("2 migrations ran.");
    app.command("duckdb:migrate")
        .await
        .assert_successful()
        .assert_error_output_contains("No pending migrations found.");
}

#[laravel::test]
async fn a_failing_migration_rolls_back_and_runs_again_on_the_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = app(Some(&path), vec![events(), failing()]);

    TOTALS_FAIL.store(true, Ordering::SeqCst);
    let failed = app.scope(async || duck::query!("SELECT 1").select().await).await;
    let reader = common::file(&path);
    let (totals_table, rows_after_failure) = reader
        .scope(async || {
            let totals = has_table("totals").await;
            let rows = recorded().await;
            duck::close().await.unwrap();
            (totals, rows)
        })
        .await;
    TOTALS_FAIL.store(false, Ordering::SeqCst);
    let (totals, rows) = app
        .scope(async || {
            let totals = duck::query!("SELECT count(*) FROM totals").scalar::<i64>().await;
            (totals, recorded().await)
        })
        .await;

    let Err(Error::Migration { name, message }) = failed else {
        panic!("expected a migration error, got {failed:?}");
    };
    assert_eq!(name, CREATE_TOTALS);
    assert!(message.contains("the totals are broken"), "{message}");
    assert_eq!(totals_table, Ok(false), "the failed migration rolled back");
    assert_eq!(rows_after_failure, Ok(ran(&[(CREATE_EVENTS, 1), (CREATE_DAILY, 1)])));
    assert_eq!(totals, Ok(Some(0)));
    assert_eq!(
        rows,
        Ok(ran(&[(CREATE_EVENTS, 1), (CREATE_DAILY, 1), (CREATE_TOTALS, 2)]))
    );
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn duplicate_names_stop_the_application_from_booting() {
    let app = common::configure_with([("DUCKDB_PATH", ":memory:")], |duck| {
        duck.migrations(events()).migrations(later()).migrations(events());
    })
    .create();

    let booted = app.boot().await;

    let error = booted.unwrap_err().to_string();
    assert!(
        error.ends_with(&format!(
            "DuckDB migrations are registered more than once: `{CREATE_EVENTS}`, `{CREATE_DAILY}`"
        )),
        "{error}"
    );
}

#[laravel::test]
async fn status_lists_every_migration_and_whether_it_ran() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let first = app(Some(&path), vec![events()]);
    open_and_close(&first).await;
    let second = app(Some(&path), vec![events(), later()]);
    let renamed = app(Some(&path), vec![later()]);

    let status = second.command("duckdb:migrate:status").await;
    let still_pending = second.command("duckdb:migrate:status").await;
    let not_registered = renamed.command("duckdb:migrate:status").await;

    status.assert_successful();
    assert_eq!(
        status_line(status.output(), CREATE_EVENTS),
        format!("{CREATE_EVENTS} 1 ran")
    );
    assert_eq!(
        status_line(status.output(), CREATE_REPORTS),
        format!("{CREATE_REPORTS} pending")
    );
    assert_eq!(
        status_line(still_pending.output(), CREATE_REPORTS),
        format!("{CREATE_REPORTS} pending"),
        "the status doesn't run the migrations"
    );
    assert_eq!(
        status_line(not_registered.output(), CREATE_DAILY),
        format!("{CREATE_DAILY} 1 ran, not registered")
    );
}

#[laravel::test]
async fn status_marks_a_pending_migration_older_than_one_that_ran() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let first = app(Some(&path), vec![later()]);
    open_and_close(&first).await;
    let second = app(Some(&path), vec![events(), later()]);

    let status = second.command("duckdb:migrate:status").await;

    status.assert_successful();
    assert_eq!(
        status_line(status.output(), CREATE_EVENTS),
        format!("{CREATE_EVENTS} pending, out of order")
    );
    assert_eq!(
        status_line(status.output(), CREATE_REPORTS),
        format!("{CREATE_REPORTS} 1 ran")
    );
}

#[laravel::test]
async fn status_without_migrations_says_so() {
    let app = app(None, vec![]);

    app.command("duckdb:migrate:status")
        .await
        .assert_successful()
        .assert_error_output_contains("No migrations found.");
}

#[laravel::test]
async fn fresh_drops_everything_and_runs_every_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = app(Some(&path), vec![events()]);
    app.scope(async || {
        duck::query!(
            "INSERT INTO events VALUES ('/about', TIMESTAMP '2026-01-02 00:00:00');
             CREATE SCHEMA archive;
             CREATE TABLE archive.events AS SELECT * FROM events;
             CREATE TABLE accounts (id INTEGER PRIMARY KEY);
             CREATE TABLE visits (id INTEGER PRIMARY KEY, account INTEGER REFERENCES accounts (id));
             CREATE TABLE clicks (visit INTEGER REFERENCES visits (id));
             CREATE VIEW recent AS SELECT * FROM events;
             CREATE SEQUENCE ids;
             CREATE MACRO twice(x) AS x * 2;
             CREATE MACRO paths() AS TABLE SELECT path FROM events;
             CREATE TYPE mood AS ENUM ('happy', 'sad');"
        )
        .unprepared()
        .await
    })
    .await
    .unwrap();

    let result = app.command("duckdb:migrate:fresh").await;
    let (objects, events, rows) = app
        .scope(async || {
            let objects = duck::query!(
                "SELECT (SELECT count(*) FROM duckdb_schemas() WHERE NOT internal AND schema_name <> 'main')
                      + (SELECT count(*) FROM duckdb_tables())
                      + (SELECT count(*) FROM duckdb_views() WHERE NOT internal)
                      + (SELECT count(*) FROM duckdb_sequences())
                      + (SELECT count(*) FROM duckdb_functions() WHERE NOT internal AND function_type IN ('macro', 'table_macro'))
                      + (SELECT count(*) FROM duckdb_types() WHERE NOT internal)"
            )
            .scalar::<i64>()
            .await;
            let events = duck::query!("SELECT count(*) FROM events").scalar::<i64>().await;
            (objects, events, recorded().await)
        })
        .await;

    result
        .assert_successful()
        .assert_error_output_contains("Dropping everything...")
        .assert_error_output_contains("2 migrations ran.");
    assert_eq!(
        objects,
        Ok(Some(3)),
        "only the events and migrations tables and the daily view are left"
    );
    assert_eq!(events, Ok(Some(1)));
    assert_eq!(rows, Ok(ran(&[(CREATE_EVENTS, 1), (CREATE_DAILY, 1)])));
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn migrate_and_fresh_ask_first_in_production() {
    let production = || {
        common::configure_with([("DUCKDB_PATH", ":memory:"), ("APP_ENV", "production")], |duck| {
            duck.migrations(events());
        })
        .create()
    };

    for command in ["duckdb:migrate", "duckdb:migrate:fresh"] {
        production()
            .command(command)
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("Command cancelled.");
        production()
            .command(command)
            .expects_confirmation("Are you sure you want to run this command?", true)
            .await
            .assert_successful()
            .assert_error_output_contains("2 migrations ran.");
        production()
            .command(&format!("{command} --force"))
            .await
            .assert_successful()
            .assert_error_output_contains("2 migrations ran.");
    }
}

#[laravel::test]
async fn migrate_and_status_name_the_process_that_holds_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.duckdb");
    let mut holder = hold::hold(&path);
    let app = app(Some(&path), vec![events()]);

    let migrate = app.command("duckdb:migrate").await;
    let status = app.command("duckdb:migrate:status").await;
    drop(holder.stdin.take());
    holder.wait().unwrap();

    for result in [migrate, status] {
        result
            .assert_exit_code(1)
            .assert_error_output_contains(&format!("is open in another process (PID {})", holder.id()))
            .assert_error_output_contains("restarting it runs them");
    }
}

#[laravel::test]
async fn make_duckdb_migration_writes_a_timestamped_migration_without_replacing_one() {
    let root = tempfile::tempdir().unwrap();
    let app = Application::configure()
        .for_testing(root.path())
        .duckdb(|_| {})
        .create();
    app.travel_to("2026-10-27T14:30:05Z".parse::<jiff::Timestamp>().unwrap());
    let path = "database/duckdb/2026_10_27_143005_create_posts_table.rs";

    app.command("make:duckdb-migration create_posts_table")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("Migration created at `{path}`."));
    let written = std::fs::read_to_string(root.path().join(path)).unwrap();
    std::fs::write(root.path().join(path), "// edited").unwrap();
    let again = app.command("make:duckdb-migration CreatePostsTable").await;
    let edited = std::fs::read_to_string(root.path().join(path)).unwrap();
    let invalid = app.command("make:duckdb-migration ../posts").await;

    assert_eq!(
        written,
        include_str!("fixtures/duckdb/generated/2026_10_27_143005_create_posts_table.rs"),
        "the same file as the fixture that the next test runs"
    );
    again
        .assert_failed()
        .assert_error_output_contains(&format!("failed to write `{path}`"));
    assert_eq!(edited, "// edited");
    invalid
        .assert_failed()
        .assert_error_output_contains("migration name `../posts` can only have letters, digits, and underscores");
}

#[laravel::test]
async fn make_duckdb_migration_takes_the_table_from_an_option() {
    let root = tempfile::tempdir().unwrap();
    let app = Application::configure()
        .for_testing(root.path())
        .duckdb(|_| {})
        .create();
    app.travel_to("2026-10-27T14:30:05Z".parse::<jiff::Timestamp>().unwrap());

    app.command("make:duckdb-migration add_path --table=page_views")
        .await
        .assert_successful();
    app.command("make:duckdb-migration backfill_totals")
        .await
        .assert_successful();
    let invalid = app
        .command_args(["make:duckdb-migration", "seed", "--create=bad\"name"])
        .await;
    let read = |name: &str| std::fs::read_to_string(root.path().join("database/duckdb").join(name)).unwrap();

    assert_eq!(
        read("2026_10_27_143005_add_path.rs"),
        "use laravel_duckdb as duck;

pub async fn migrate(_tx: &mut duck::Transaction) -> laravel::Result<()> {
    // duck::query!(tx, \"ALTER TABLE page_views ADD COLUMN ...\").statement().await?;

    Ok(())
}
"
    );
    assert_eq!(
        read("2026_10_27_143005_backfill_totals.rs"),
        "use laravel_duckdb as duck;

pub async fn migrate(_tx: &mut duck::Transaction) -> laravel::Result<()> {
    Ok(())
}
"
    );
    invalid
        .assert_failed()
        .assert_error_output_contains("table name `bad\"name` can only have letters");
}

#[laravel::test]
async fn the_generated_migration_runs() {
    let app = app(None, vec![generated()]);

    let posts = app
        .scope(async || duck::query!("SELECT count(*) FROM posts").scalar::<i64>().await)
        .await;

    assert_eq!(posts, Ok(Some(0)));
}
