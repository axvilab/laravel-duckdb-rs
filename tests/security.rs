//! What SQL may reach once a database is open: only the allowed directories, and no settings.

use std::path::{Path, PathBuf};

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, Error, RegistersDuckDb};

/// A test application in memory, rooted in `root`, with `envs`.
fn app<const N: usize>(root: &Path, envs: [(&str, &str); N]) -> Application {
    Application::configure()
        .for_testing(root)
        .duckdb(|_| {})
        .with_envs([("DUCKDB_PATH", ":memory:"), ("DUCKDB_THREADS", "2")])
        .with_envs(envs)
        .create()
}

/// Writes a CSV file with one row at `path` under `root`, and returns its absolute path.
fn csv(root: &Path, path: &str) -> String {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "x\n1\n").unwrap();

    file.to_string_lossy().into_owned()
}

async fn rows(file: &str) -> duck::Result<Option<i64>> {
    duck::query!("SELECT count(*) FROM read_csv({file})")
        .scalar::<i64>()
        .await
}

#[laravel::test]
async fn sql_reaches_files_only_in_the_allowed_directories() {
    let root = tempfile::tempdir().unwrap();
    let archived = csv(root.path(), "storage/archive/orders.csv");
    let exported = csv(root.path(), "storage/app/exports/orders.csv");
    let secret = csv(root.path(), ".env.csv");
    let app = app(root.path(), []);

    let (archived, exported, secret, attached) = app
        .scope(async || {
            let other = root.path().join("other.duckdb").to_string_lossy().into_owned();
            (
                rows(&archived).await,
                rows(&exported).await,
                rows(&secret).await,
                duck::query!("ATTACH {other} AS other").statement().await,
            )
        })
        .await;

    assert_eq!(archived, Ok(Some(1)));
    assert_eq!(exported, Ok(Some(1)));
    assert_eq!(secret, Err(Error::PathNotAllowed(root.path().join(".env.csv"))));
    assert_eq!(attached, Err(Error::PathNotAllowed(root.path().join("other.duckdb"))));
}

#[laravel::test]
async fn sql_can_not_change_the_settings_or_open_up() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path(), []);

    let refused = app
        .scope(async || {
            [
                ("threads", duck::query!("SET threads = 1").unprepared().await),
                (
                    "external access",
                    duck::query!("SET enable_external_access = true").unprepared().await,
                ),
                (
                    "the lock",
                    duck::query!("SET lock_configuration = false").unprepared().await,
                ),
                (
                    "the directories",
                    duck::query!("RESET allowed_directories").unprepared().await,
                ),
                ("an extension", duck::query!("LOAD icu").unprepared().await),
            ]
        })
        .await;

    for (sql, result) in refused {
        assert!(matches!(result, Err(Error::Query(_))), "{sql}: {result:?}");
    }
}

#[laravel::test]
async fn external_access_and_settings_can_be_opened_up() {
    let root = tempfile::tempdir().unwrap();
    let secret = csv(root.path(), ".env.csv");
    let app = app(
        root.path(),
        [
            ("DUCKDB_EXTERNAL_ACCESS", "true"),
            ("DUCKDB_LOCK_CONFIGURATION", "false"),
        ],
    );

    let (read, set) = app
        .scope(async || {
            let read = rows(&secret).await;
            let set = duck::query!("SET threads = 1").statement().await;
            (read, set)
        })
        .await;

    assert_eq!(read, Ok(Some(1)));
    assert_eq!(set, Ok(()));
}

#[laravel::test]
async fn a_directory_can_be_allowed() {
    let root = tempfile::tempdir().unwrap();
    let report = csv(root.path(), "reports/2026/q4.csv");
    let app = Application::configure()
        .for_testing(root.path())
        .duckdb(|_| {})
        .with_envs([("DUCKDB_PATH", ":memory:"), ("DUCKDB_THREADS", "2")])
        .with_config(|config, _| {
            config
                .section_mut::<duck::DuckDbConfig>()
                .allow_directory(PathBuf::from("reports"));
        })
        .create();

    let read = app.scope(async || rows(&report).await).await;

    assert_eq!(read, Ok(Some(1)));
}

#[laravel::test]
async fn the_temporary_directory_can_be_capped() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path(), [("DUCKDB_MAX_TEMP_DIRECTORY_SIZE", "2GiB")]);

    let size = app
        .scope(async || {
            duck::query!("SELECT current_setting('max_temp_directory_size')")
                .scalar::<String>()
                .await
        })
        .await;

    assert_eq!(size, Ok(Some("2.0 GiB".to_owned())));
}
