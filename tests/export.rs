mod common;

use std::path::{Path, PathBuf};

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, DuckDbConfig, Error, Format, RegistersDuckDb};

/// A test application in memory, rooted in a directory of its own, so exports land there.
fn app(root: &Path) -> Application {
    Application::configure()
        .for_testing(root)
        .duckdb(|_| {})
        .with_envs([("DUCKDB_PATH", ":memory:"), ("DUCKDB_THREADS", "2")])
        .with_config(|config, _| {
            config.section_mut::<DuckDbConfig>().allow_directory("reports");
        })
        .create()
}

async fn events() -> duck::Result<()> {
    duck::query!("CREATE TABLE events AS SELECT range AS id, 'page ' || range AS title FROM range(100)")
        .statement()
        .await
}

#[laravel::test]
async fn a_query_exports_into_each_format_and_reads_back() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path());

    let (written, read) = app
        .scope(async || {
            events().await.unwrap();
            let from = 90;
            let mut written = Vec::new();
            for (format, file) in [
                (Format::Parquet, "storage/app/exports/events.parquet"),
                (Format::Csv, "storage/app/exports/csv/events.csv"),
                (Format::Json, "reports/events.json"),
            ] {
                let query = duck::query!("SELECT * FROM events WHERE id >= {from} ORDER BY id");
                written.push(duck::export(query, file, format).await.unwrap());
            }
            let [parquet, csv, json] = [
                "storage/app/exports/events.parquet",
                "storage/app/exports/csv/events.csv",
                "reports/events.json",
            ]
            .map(|file| root.path().join(file).to_string_lossy().into_owned());
            let read = duck::query!(
                "SELECT (SELECT count(*) FROM read_parquet({parquet}))
                      + (SELECT count(*) FROM read_csv({csv}, header = true))
                      + (SELECT count(*) FROM read_json({json}))"
            )
            .scalar::<i64>()
            .await;
            (written, read)
        })
        .await;

    assert_eq!(written, [10, 10, 10]);
    assert_eq!(read, Ok(Some(30)));
    let csv = std::fs::read_to_string(root.path().join("storage/app/exports/csv/events.csv")).unwrap();
    assert!(csv.starts_with("id,title\n90,page 90\n"), "{csv}");
}

#[laravel::test]
async fn an_export_outside_the_allowed_directories_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path());

    let refused = app
        .scope(async || {
            events().await.unwrap();
            let mut refused = Vec::new();
            for file in [
                "storage/app/database.duckdb",
                "storage/app/exports/../app.json",
                "/tmp/events.csv",
            ] {
                refused.push(duck::export(duck::query!("SELECT * FROM events"), file, Format::Csv).await);
            }
            refused
        })
        .await;

    assert_eq!(
        refused,
        [
            Err(Error::PathNotAllowed(PathBuf::from("storage/app/database.duckdb"))),
            Err(Error::PathNotAllowed(PathBuf::from("storage/app/exports/../app.json"))),
            Err(Error::PathNotAllowed(PathBuf::from("/tmp/events.csv"))),
        ]
    );
    assert!(!root.path().join("storage/app/database.duckdb").exists());
}

#[laravel::test]
async fn an_export_in_a_transaction_sees_its_writes() {
    let root = tempfile::tempdir().unwrap();
    let app = app(root.path());

    let written = app
        .scope(async || {
            events().await?;
            duck::transaction(async |tx| {
                duck::query!(tx, "DELETE FROM events WHERE id < 50").execute().await?;
                Ok(duck::export(
                    duck::query!(tx, "SELECT * FROM events"),
                    "reports/left.parquet",
                    Format::Parquet,
                )
                .await?)
            })
            .await
        })
        .await;

    assert_eq!(written.unwrap(), 50);
}
