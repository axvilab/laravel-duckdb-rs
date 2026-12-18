//! `refresh_duckdb`: a database of its own in memory for each test application, migrated.

use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, RegistersDuckDb};

duck::migrations!(fn events = "tests/fixtures/duckdb/events");

/// A test application that refreshes DuckDB, whose `DUCKDB_PATH` names a file in `dir`.
fn configure(dir: &tempfile::TempDir) -> ApplicationBuilder {
    let path = dir.path().join("app.duckdb");

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .duckdb(|duck| {
            duck.migrations(events());
        })
        .refresh_duckdb()
        .with_envs([("DUCKDB_THREADS", "2")])
        .with_envs([("DUCKDB_PATH", path.to_str().unwrap())])
}

async fn paths() -> duck::Result<Option<i64>> {
    duck::query!("SELECT count(*) FROM events").scalar::<i64>().await
}

#[laravel::test]
async fn each_test_application_gets_a_migrated_database_of_its_own_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let first = configure(&dir).create();
    let second = configure(&dir).create();
    first.boot().await.unwrap();
    second.boot().await.unwrap();

    let (written, daily) = first
        .scope(async || {
            duck::query!("INSERT INTO events VALUES ('/a', TIMESTAMP '2026-12-18 12:00:00')")
                .execute()
                .await?;
            let daily = duck::query!("SELECT count(*) FROM daily").scalar::<i64>().await?;
            Ok::<_, duck::Error>((paths().await?, daily))
        })
        .await
        .unwrap();
    let untouched = second.scope(paths).await;

    assert_eq!(written, Some(2), "the migration's row and the test's");
    assert_eq!(daily, Some(2), "every migration ran");
    assert_eq!(untouched, Ok(Some(1)), "the second application has its own database");
    assert!(
        !dir.path().join("app.duckdb").exists(),
        "nothing was written to the file"
    );
}

#[laravel::test]
async fn refresh_duckdb_works_without_duckdb() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
        .create();

    let one = app.scope(async || duck::query!("SELECT 1").scalar::<i32>().await).await;

    assert_eq!(one, Ok(Some(1)));
}

#[laravel::test]
async fn refresh_duckdb_runs_only_in_the_testing_environment() {
    let dir = tempfile::tempdir().unwrap();
    let app = configure(&dir).with_envs([("APP_ENV", "production")]).create();

    let booted = app.boot().await;

    let error = booted.unwrap_err().to_string();
    assert!(
        error.contains("only runs when `APP_ENV` is `testing`, not `production`"),
        "{error}"
    );
}
