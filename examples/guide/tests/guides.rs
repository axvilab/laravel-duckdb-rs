//! The guides' code, run against a test database of its own.

use guide::{app, app_database, appends, exports, one_process, queries, stats, transactions};
use laravel::foundation::ApplicationBuilder;
use laravel::time::civil::date;
use laravel_duckdb::{self as duck, RegistersDuckDb};

fn configure() -> ApplicationBuilder {
    app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
}

async fn views() -> duck::Result<()> {
    duck::query!(
        "INSERT INTO page_views VALUES
             ('/', 200, TIMESTAMP '2026-12-17 10:00:00'),
             ('/', 500, TIMESTAMP '2026-12-18 10:00:00'),
             ('/pricing', 404, TIMESTAMP '2026-12-18 11:00:00')"
    )
    .execute()
    .await?;

    Ok(())
}

#[laravel::test]
async fn the_queries_of_the_guide_run() {
    let app = configure().create();

    let (stats, row, scalars, bindings, deleted) = app
        .scope(async || {
            views().await?;
            let stats = queries::path_stats().await?;
            let row = queries::rows().await?;
            let scalars = queries::scalars().await?;
            let filter = queries::Filter { status: 500 };
            let bindings = queries::bindings("/", &["/", "/pricing"], &filter).await?;
            let deleted = queries::writes().await?;
            Ok::<_, duck::Error>((stats, row, scalars, bindings, deleted))
        })
        .await
        .unwrap();

    assert_eq!(stats[0].path, "/");
    assert_eq!(stats[0].count, 2);
    assert_eq!(stats[0].last_status, Some(500));
    assert_eq!(stats[0].statuses, [200, 500]);
    assert!(row.is_some());
    assert_eq!(scalars.0, Some(3));
    assert_eq!(
        (bindings.0.len(), bindings.1.len(), bindings.2.len(), bindings.3.len()),
        (2, 3, 1, 3)
    );
    assert_eq!(deleted, 1);
}

#[laravel::test]
async fn the_transactions_and_appends_of_the_guide_run() {
    let app = configure().create();
    let day = date(2026, 12, 18);

    let daily = app
        .scope(async || {
            views().await?;
            transactions::rebuild(day).await?;
            transactions::count(day).await?;
            appends::tuples(date(2026, 12, 1)).await?;
            appends::append_and_flush(Vec::new()).await?;
            one_process::rebuild_daily_views().await?;
            Ok::<_, laravel::Error>(
                duck::query!("SELECT views FROM daily_views WHERE day = {day}")
                    .scalar::<i64>()
                    .await?,
            )
        })
        .await
        .unwrap();

    assert_eq!(daily, Some(2), "rebuilt from the page views");
}

#[laravel::test]
async fn an_export_of_the_guide_writes_its_file() {
    let root = tempfile::tempdir().unwrap();
    let app = app::configure().for_testing(root.path()).refresh_duckdb().create();

    let rows = app
        .scope(async || {
            views().await?;
            exports::export(laravel::time::Timestamp::UNIX_EPOCH).await
        })
        .await;

    assert_eq!(rows, Ok(3));
    assert!(root.path().join("storage/app/exports/page-views.parquet").is_file());
}

#[laravel::test]
async fn without_the_app_database_the_attach_says_what_to_do() {
    let app = configure().create();

    let attached = app.scope(app_database::attach_now).await;

    assert!(
        matches!(attached, Err(duck::Error::AppDatabase(ref message)) if message.contains("set `DATABASE_URL`")),
        "{attached:?}"
    );
}

#[laravel::test]
async fn the_slow_query_listener_registers_as_the_application_boots() {
    let app = configure()
        .with_providers(|providers| {
            providers.add(guide::tracing::SlowQueriesServiceProvider);
        })
        .create();

    let booted = app.boot().await;
    let ran = app
        .scope(async || stats::top_pages(laravel::time::Timestamp::UNIX_EPOCH).await)
        .await;

    assert!(booted.is_ok(), "{booted:?}");
    assert!(ran.is_ok());
}
