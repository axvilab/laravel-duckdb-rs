mod common;
mod hold;

use std::path::Path;

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDbConfig, Error, Extension};

duck::migrations!(fn events = "tests/fixtures/duckdb/events");
duck::migrations!(fn later = "tests/fixtures/duckdb/later");

/// The cells of the table row that starts with `first`, joined by spaces.
fn row(output: &str, first: &str) -> String {
    output
        .lines()
        .map(|line| {
            line.split(['│', '┆'])
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect::<Vec<_>>()
        })
        .find(|cells| cells.first() == Some(&first))
        .map_or_default(|cells| cells.join(" "))
}

#[laravel::test]
async fn status_shows_the_file_tables_and_pending_migrations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let first = common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
        duck.migrations(events());
    })
    .create();
    first
        .scope(async || {
            duck::query!("CREATE SCHEMA audit; CREATE TABLE audit.visits AS SELECT range AS id FROM range(3)")
                .unprepared()
                .await?;
            duck::close().await
        })
        .await
        .unwrap();
    let app = common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
        duck.migrations(events()).migrations(later());
    })
    .create();

    let result = app.command("duckdb:status").await;
    let output = result.output();

    result.assert_successful();
    assert!(row(output, "DuckDB").starts_with("DuckDB v"), "{output}");
    assert!(row(output, "File").contains("app.duckdb"), "{output}");
    assert_eq!(row(output, "Pending migrations"), "Pending migrations 1", "{output}");
    assert_eq!(
        row(output, "Appended rows waiting"),
        "",
        "the status opened nothing: {output}"
    );
    assert_eq!(row(output, "audit.visits"), "audit.visits 3", "{output}");
    assert_eq!(row(output, "events"), "events 1", "{output}");
    assert_eq!(row(output, "duckdb_migrations"), "duckdb_migrations 2", "{output}");
    let reports = app
        .scope(async || {
            let reports = duck::query!("SELECT count(*) FROM duckdb_tables() WHERE table_name = 'reports'")
                .scalar::<i64>()
                .await;
            duck::close().await.unwrap();
            reports
        })
        .await;
    assert_eq!(reports, Ok(Some(1)), "the next open runs the pending migration");
}

#[laravel::test]
async fn status_shows_the_append_queue_of_an_open_database() {
    let app = common::memory();
    app.scope(async || duck::query!("CREATE TABLE t (x INTEGER)").statement().await)
        .await
        .unwrap();

    let result = app.command("duckdb:status").await;

    result.assert_successful();
    assert_eq!(row(result.output(), "File"), "File none: in memory");
    assert_eq!(row(result.output(), "Appended rows waiting"), "Appended rows waiting 0");
    assert_eq!(row(result.output(), "t"), "t 0");
}

#[laravel::test]
async fn status_prints_the_file_and_the_hint_when_the_server_holds_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.duckdb");
    let mut holder = hold::hold(&path);
    let app = common::file(&path);

    let result = app.command("duckdb:status").await;
    drop(holder.stdin.take());
    holder.wait().unwrap();

    result
        .assert_exit_code(1)
        .assert_error_output_contains(&format!("(PID {})", holder.id()))
        .assert_error_output_contains("The server holds the DuckDB file");
    assert!(
        row(result.output(), "File").contains("held.duckdb"),
        "{}",
        result.output()
    );
}

#[laravel::test]
async fn summarize_prints_a_table_or_a_query() {
    let app = common::memory();
    app.scope(async || {
        duck::query!("CREATE TABLE scores AS SELECT range AS score, 'p' || (range % 3) AS player FROM range(10)")
            .statement()
            .await
    })
    .await
    .unwrap();

    let table = app.command("duckdb:summarize scores").await;
    let query = app
        .command_args([
            "duckdb:summarize",
            "SELECT score * 2 AS doubled FROM scores WHERE score < 5",
        ])
        .await;
    let invalid = app
        .command_args(["duckdb:summarize", "scores; DROP TABLE scores"])
        .await;

    table.assert_successful();
    assert_eq!(
        row(table.output(), "score"),
        "score BIGINT 0 9 10 4.5 3.0276503540974917 2 4 7 10 0.00",
        "{}",
        table.output()
    );
    assert!(
        row(table.output(), "player").starts_with("player VARCHAR p0 p2"),
        "{}",
        table.output()
    );
    query.assert_successful();
    assert!(
        row(query.output(), "doubled").starts_with("doubled BIGINT 0 8"),
        "{}",
        query.output()
    );
    invalid
        .assert_failed()
        .assert_error_output_contains("is neither a table name nor a query");
}

#[laravel::test]
async fn extensions_install_says_when_none_are_enabled() {
    common::memory()
        .command("duckdb:extensions:install")
        .await
        .assert_successful()
        .assert_error_output_contains("No DuckDB extensions are enabled.");
}

/// A test application whose default connection loads `icu` from the directory `extensions`.
fn with_icu(extensions: &Path) -> Application {
    common::with_default(ConnectionConfig::memory().extension(Extension::Icu))
        .with_envs([("DUCKDB_EXTENSION_DIRECTORY", extensions.to_str().unwrap())])
        .create()
}

#[laravel::test]
async fn an_extension_loads_only_once_it_is_installed() {
    let extensions = tempfile::tempdir().unwrap();
    let app = with_icu(extensions.path());

    let before = app.scope(async || duck::query!("SELECT 1").select().await).await;
    let installed = app.command("duckdb:extensions:install").await;
    let again = app.command("duckdb:extensions:install").await;
    let reopened = with_icu(extensions.path());
    let zoned = reopened
        .scope(async || {
            duck::query!("SELECT year(TIMESTAMPTZ '2026-06-01 12:00:00+00')")
                .scalar::<i64>()
                .await
        })
        .await;

    assert_eq!(before.unwrap_err(), Error::ExtensionNotInstalled(Extension::Icu));
    installed
        .assert_successful()
        .assert_error_output_contains("Installed `icu`.");
    again
        .assert_successful()
        .assert_error_output_contains("`icu` is installed already.");
    assert_eq!(zoned, Ok(Some(2026)));
}

#[laravel::test]
async fn an_extension_that_is_not_enabled_is_never_downloaded() {
    let extensions = tempfile::tempdir().unwrap();
    let app = common::configure([
        ("DUCKDB_PATH", ":memory:"),
        ("DUCKDB_EXTENSION_DIRECTORY", extensions.path().to_str().unwrap()),
    ])
    .create();

    let zoned = app
        .scope(async || {
            duck::query!("SELECT year(TIMESTAMPTZ '2026-06-01 12:00:00+00')")
                .scalar::<i64>()
                .await
        })
        .await;

    let Err(Error::Query(message)) = zoned else {
        panic!("expected DuckDB's error, got {zoned:?}");
    };
    assert!(message.contains("icu"), "{message}");
    assert_eq!(
        std::fs::read_dir(extensions.path()).unwrap().count(),
        0,
        "nothing was downloaded"
    );
}

#[test]
fn extensions_read_from_the_environment() {
    let env = laravel::config::Env::from_iter([("DUCKDB_EXTENSIONS", "postgres, icu"), ("DUCKDB_PATH", ":memory:")]);
    let config = DuckDbConfig::from_env(&env);
    let bad = laravel::config::Env::from_iter([("DUCKDB_EXTENSIONS", "postgres,oracle")]);
    let _ = DuckDbConfig::from_env(&bad);

    assert!(env.validate().is_ok());
    assert_eq!(
        config.connections["default"]
            .extensions
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [Extension::Postgres, Extension::Icu]
    );
    assert!(
        bad.validate()
            .unwrap_err()
            .to_string()
            .contains("`oracle` isn't an extension")
    );
}
