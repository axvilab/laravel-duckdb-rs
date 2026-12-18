//! Attaching the application's own database, and `duckdb:archive`, with SQLite as that
//! database, and with PostgreSQL when `LARAVEL_DUCKDB_TEST_POSTGRES_URL` names a server to
//! use.

#![cfg(feature = "sqlite")]

mod common;

use std::path::Path;

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, Error, Extension, RegistersDuckDb};

const POSTGRES_URL: &str = "LARAVEL_DUCKDB_TEST_POSTGRES_URL";

/// Installs an extension into DuckDB's own directory, as `duckdb:extensions:install` does.
fn install(extension: &str) {
    duckdb::Connection::open_in_memory()
        .unwrap()
        .execute_batch(&format!("INSTALL {extension}"))
        .unwrap();
}

/// Makes `app.sqlite` in `root` with an `orders` table, its times written as Laravel Rust
/// writes them into SQLite.
fn sqlite_orders(root: &Path) {
    install("sqlite");
    let connection = duckdb::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "LOAD sqlite;
             ATTACH '{}' AS app (TYPE sqlite);
             CREATE TABLE app.orders (id INTEGER PRIMARY KEY, total INTEGER, created_at datetime);
             INSERT INTO app.orders VALUES
                 (1, 10, '2025-01-15T10:00:00.000000000+00:00'),
                 (2, 20, '2025-02-10T10:00:00.000000000+00:00'),
                 (3, 30, '2025-02-20T10:00:00.000000000+00:00'),
                 (4, 40, '2026-12-01T10:00:00.000000000+00:00');",
            root.join("app.sqlite").display()
        ))
        .unwrap();
}

/// A test application rooted in `root`, on the SQLite database there, with `envs`.
fn app<const N: usize>(root: &Path, envs: [(&str, &str); N]) -> Application {
    let app = Application::configure()
        .for_testing(root)
        .duckdb(|_| {})
        .with_envs([
            ("DUCKDB_PATH", ":memory:"),
            ("DUCKDB_THREADS", "2"),
            ("DUCKDB_EXTENSIONS", "sqlite"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite://app.sqlite"),
        ])
        .with_envs(envs)
        .create();
    app.travel_to("2026-12-18T12:00:00Z".parse::<jiff::Timestamp>().unwrap());

    app
}

async fn app_orders() -> duck::Result<Option<i64>> {
    duck::query!("SELECT count(*) FROM app.orders").scalar::<i64>().await
}

#[laravel::test]
async fn the_app_database_attaches_read_only_and_joins_duckdb_tables() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), [("DUCKDB_EXTERNAL_ACCESS", "true")]);

    let (first, second, joined, write) = app
        .scope(async || {
            let first = duck::attach_app_database().await;
            let second = duck::attach_app_database().await;
            duck::query!("CREATE TABLE refunds AS SELECT 2 AS order_id")
                .statement()
                .await
                .unwrap();
            let joined = duck::query!("SELECT sum(o.total) FROM app.orders o JOIN refunds r ON r.order_id = o.id")
                .scalar::<i64>()
                .await;
            let write = duck::query!("DELETE FROM app.orders").execute().await;
            (first, second, joined, write)
        })
        .await;

    assert_eq!(first, Ok(()));
    assert_eq!(second, Ok(()), "attaching again does nothing");
    assert_eq!(joined, Ok(Some(20)));
    assert!(
        matches!(write, Err(Error::Query(ref message)) if message.contains("read-only")),
        "{write:?}"
    );
}

#[laravel::test]
async fn the_app_database_can_attach_as_duckdb_opens() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), [("DUCKDB_ATTACH_APP_DATABASE", "true")]);

    let (orders, again) = app
        .scope(async || (app_orders().await, duck::attach_app_database().await))
        .await;

    assert_eq!(orders, Ok(Some(4)));
    assert_eq!(again, Ok(()), "attaching what's attached does nothing");
}

#[laravel::test]
async fn without_external_access_the_app_database_attaches_only_as_duckdb_opens() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), []);

    let attached = app.scope(duck::attach_app_database).await;

    let Err(Error::AppDatabase(message)) = attached else {
        panic!("expected the hint, got {attached:?}");
    };
    assert!(message.contains("DUCKDB_ATTACH_APP_DATABASE=true"), "{message}");
}

#[laravel::test]
async fn attaching_needs_the_extension_enabled() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), [("DUCKDB_EXTENSIONS", "")]);

    let attached = app.scope(duck::attach_app_database).await;

    assert_eq!(attached, Err(Error::ExtensionNotEnabled(Extension::Sqlite)));
    assert!(
        attached
            .unwrap_err()
            .to_string()
            .contains("add `.extension(Extension::Sqlite)`")
    );
}

#[laravel::test]
async fn a_database_in_memory_can_not_be_attached() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path(), [("DATABASE_URL", "sqlite::memory:")]);

    let attached = app.scope(duck::attach_app_database).await;

    assert!(matches!(attached, Err(Error::AppDatabase(_))), "{attached:?}");
}

#[laravel::test]
async fn compaction_keeps_views_that_read_the_app_database() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(
        root.path(),
        [("DUCKDB_PATH", "duck.duckdb"), ("DUCKDB_ATTACH_APP_DATABASE", "true")],
    );
    app.scope(async || {
        duck::query!("CREATE VIEW big_orders AS SELECT * FROM app.orders WHERE total > 15")
            .statement()
            .await
    })
    .await
    .unwrap();

    let compacted = app.command("duckdb:compact").await;
    let big = app
        .scope(async || duck::query!("SELECT count(*) FROM big_orders").scalar::<i64>().await)
        .await;

    compacted.assert_successful();
    assert_eq!(big, Ok(Some(3)));
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn archive_dry_run_counts_and_moves_nothing() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), [("DUCKDB_ATTACH_APP_DATABASE", "true")]);

    let result = app.command("duckdb:archive orders --older-than 180d --dry-run").await;

    result.assert_successful().assert_error_output_contains(
        "3 rows of `orders` older than 2026-06-21T12:00:00Z would move to storage/archive/orders.",
    );
    assert!(!root.path().join("storage/archive").exists());
    let orders = app.scope(app_orders).await;
    assert_eq!(orders, Ok(Some(4)));
}

#[laravel::test]
async fn archive_moves_old_rows_into_parquet_files_by_month() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), [("DUCKDB_ATTACH_APP_DATABASE", "true")]);

    let result = app.command("duckdb:archive orders --older-than 6months").await;
    let again = app.command("duckdb:archive orders --older-than 6months").await;
    let directory = root.path().join("storage/archive/orders");
    let files = directory.join("**/*.parquet").to_string_lossy().into_owned();
    let (archived, left) = app
        .scope(async || {
            let archived = duck::query!(
                "SELECT year, month, count(*) AS orders, sum(total) AS total
                 FROM read_parquet({files}, hive_partitioning = true) GROUP BY ALL ORDER BY ALL"
            )
            .select()
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.try_get::<i64>("year").unwrap(),
                    row.try_get::<i64>("month").unwrap(),
                    row.try_get::<i64>("orders").unwrap(),
                    row.try_get::<i64>("total").unwrap(),
                )
            })
            .collect::<Vec<_>>();
            (archived, app_orders().await)
        })
        .await;

    result
        .assert_successful()
        .assert_error_output_contains("3 rows archived to storage/archive/orders.");
    again
        .assert_successful()
        .assert_error_output_contains("nothing to archive");
    assert!(directory.join("year=2025/month=2").is_dir());
    assert_eq!(archived, [(2025, 1, 1, 10), (2025, 2, 2, 50)]);
    assert_eq!(left, Ok(Some(1)), "only the recent order stays");
}

#[laravel::test]
async fn archive_asks_first_in_production() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let production = || app(root.path(), [("APP_ENV", "production")]);

    production()
        .command("duckdb:archive orders --older-than 1y --to storage/cold")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Command cancelled.");
    assert!(!root.path().join("storage/cold").exists());
    production()
        .command("duckdb:archive orders --older-than 1y --to storage/cold --force")
        .await
        .assert_successful()
        .assert_error_output_contains("3 rows archived to storage/cold/orders.");
}

#[laravel::test]
async fn archive_refuses_names_that_are_not_names() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path(), []);

    app.command_args(["duckdb:archive", "orders; DROP TABLE x", "--older-than", "1d"])
        .await
        .assert_failed()
        .assert_error_output_contains("isn't a table or column name");
    app.command_args(["duckdb:archive", "orders", "--older-than", "-1d"])
        .await
        .assert_failed();
}

#[laravel::test]
async fn archive_needs_the_extension_enabled() {
    let root = tempfile::tempdir().unwrap();
    sqlite_orders(root.path());
    let app = app(root.path(), [("DUCKDB_EXTENSIONS", "")]);

    app.command("duckdb:archive orders --older-than 1d")
        .await
        .assert_failed()
        .assert_error_output_contains("the DuckDB extension `sqlite` isn't enabled");
}

/// The PostgreSQL server to test against, or `None` with a note on how to name one.
fn postgres_url() -> Option<String> {
    let url = std::env::var(POSTGRES_URL).ok();
    if url.is_none() {
        eprintln!("skipped: set {POSTGRES_URL} to a PostgreSQL database the test may write to");
    }

    url
}

#[laravel::test]
async fn the_app_database_attaches_from_postgres_and_archives() {
    let Some(url) = postgres_url() else {
        return;
    };
    install("postgres");
    let root = tempfile::tempdir().unwrap();
    let setup = duckdb::Connection::open_in_memory().unwrap();
    setup
        .execute_batch(&format!(
            "LOAD postgres;
             ATTACH '{url}' AS pg (TYPE postgres);
             CALL postgres_execute('pg', 'DROP TABLE IF EXISTS duckdb_test_orders');
             CALL postgres_execute('pg', 'CREATE TABLE duckdb_test_orders (id bigint primary key, total integer, created_at timestamp(0) with time zone)');
             CALL postgres_execute('pg', 'INSERT INTO duckdb_test_orders VALUES (1, 10, ''2025-01-15 10:00:00+00''), (2, 20, ''2026-12-01 10:00:00+00'')');
             DETACH pg;"
        ))
        .unwrap();
    drop(setup);
    let app = app(
        root.path(),
        [
            ("DUCKDB_EXTENSIONS", "postgres"),
            ("DUCKDB_ATTACH_APP_DATABASE", "true"),
            ("DB_CONNECTION", "pgsql"),
            ("DATABASE_URL", url.as_str()),
        ],
    );

    let (total, databases) = app
        .scope(async || {
            let total = duck::query!("SELECT sum(total) FROM app.duckdb_test_orders")
                .scalar::<i64>()
                .await;
            let databases = duck::query!("SELECT string_agg(path, ' ') FROM duckdb_databases()")
                .scalar::<String>()
                .await;
            (total, databases)
        })
        .await;
    let archived = app
        .command("duckdb:archive duckdb_test_orders --older-than 1y --force")
        .await;
    let files = root
        .path()
        .join("storage/archive/duckdb_test_orders/year=2025/month=1")
        .is_dir();

    assert_eq!(total, Ok(Some(30)));
    let password = url::Url::parse(&url).unwrap().password().unwrap_or_default().to_owned();
    assert!(
        password.is_empty() || !databases.unwrap().unwrap_or_default().contains(&password),
        "the password isn't in the attached database's path"
    );
    archived
        .assert_successful()
        .assert_error_output_contains("1 row archived");
    assert!(files);
}

#[laravel::test]
async fn a_wrong_postgres_password_is_not_in_the_error() {
    let Some(url) = postgres_url() else {
        return;
    };
    install("postgres");
    let mut wrong = url::Url::parse(&url).unwrap();
    wrong.set_password(Some("wr0ng-Pa55")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let app = app(
        root.path(),
        [
            ("DUCKDB_EXTENSIONS", "postgres"),
            ("DUCKDB_ATTACH_APP_DATABASE", "true"),
            ("DATABASE_URL", wrong.as_str()),
        ],
    );

    let attached = app.scope(app_orders).await;

    let Err(Error::Query(message)) = attached else {
        panic!("expected DuckDB's error, got {attached:?}");
    };
    assert!(!message.contains("wr0ng-Pa55"), "{message}");
}
