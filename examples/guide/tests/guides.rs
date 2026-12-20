//! The guides' code, run against a test database of its own.

use guide::{
    app, app_database, appends, exports, functions, one_process, queries, search, stats, time_series, transactions,
    vectors,
};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::MakesConsoleRequests;
use laravel::time::civil::date;
use laravel::time::{Timestamp, ToSpan};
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

    let (stats, row, scalars, bindings, built, deleted) = app
        .scope(async || {
            views().await?;
            let filters = queries::ViewFilters {
                min_status: Some(400),
                paths: Vec::new(),
                sort: "viewed_at".to_owned(),
                descending: true,
            };
            let built = queries::filtered_views(&filters).await?;
            let stats = queries::path_stats().await?;
            let row = queries::rows().await?;
            let scalars = queries::scalars().await?;
            let filter = queries::Filter { status: 500 };
            let bindings = queries::bindings("/", &["/", "/pricing"], &filter).await?;
            let deleted = queries::writes().await?;
            Ok::<_, duck::Error>((stats, row, scalars, bindings, built, deleted))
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
    assert_eq!(
        built
            .iter()
            .map(|view| (view.path.as_str(), view.status))
            .collect::<Vec<_>>(),
        [("/pricing", 404), ("/", 500)]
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

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

#[laravel::test]
async fn the_time_series_recipes_of_the_guide_run() {
    let app = configure().create();

    let (buckets, filled, releases, statuses, last, distinct) = app
        .scope(async || {
            duck::query!(
                "INSERT INTO page_views VALUES
                     ('/', 200, TIMESTAMP '2026-12-18 10:01:00'),
                     ('/', 500, TIMESTAMP '2026-12-18 10:03:00'),
                     ('/pricing', 200, TIMESTAMP '2026-12-18 10:04:00'),
                     ('/pricing', 404, TIMESTAMP '2026-12-18 10:16:00'),
                     ('/', 500, TIMESTAMP '2026-12-18 10:17:00');
                 INSERT INTO deploys VALUES
                     ('v1', TIMESTAMP '2026-12-18 09:00:00'),
                     ('v2', TIMESTAMP '2026-12-18 10:10:00');"
            )
            .unprepared()
            .await?;
            let since = at("2026-12-18T10:00:00Z");
            let buckets = time_series::views_per_bucket(5.minutes(), since).await?;
            let filled = time_series::views_without_gaps(5.minutes(), since, at("2026-12-18T10:20:00Z")).await?;
            let releases = time_series::errors_per_release().await?;
            let statuses = time_series::statuses_per_path().await?;
            let last = time_series::last_view_per_path().await?;
            let distinct = time_series::distinct_paths(since).await?;
            Ok::<_, duck::Error>((buckets, filled, releases, statuses, last, distinct))
        })
        .await
        .unwrap();

    let bucket = |time: &str, views: i64| time_series::Bucket {
        bucket: at(time),
        views,
    };
    assert_eq!(
        buckets,
        [bucket("2026-12-18T10:00:00Z", 3), bucket("2026-12-18T10:15:00Z", 2)]
    );
    assert_eq!(
        filled,
        [
            bucket("2026-12-18T10:00:00Z", 3),
            bucket("2026-12-18T10:05:00Z", 0),
            bucket("2026-12-18T10:10:00Z", 0),
            bucket("2026-12-18T10:15:00Z", 2),
        ]
    );
    let release = |version: &str, errors: i64| time_series::ReleaseErrors {
        version: version.to_owned(),
        errors,
    };
    assert_eq!(releases, [release("v1", 1), release("v2", 1)]);
    assert_eq!(
        statuses,
        [
            time_series::Statuses {
                path: "/".to_owned(),
                ok: 1,
                not_found: 0,
                failed: 2
            },
            time_series::Statuses {
                path: "/pricing".to_owned(),
                ok: 1,
                not_found: 1,
                failed: 0
            },
        ]
    );
    assert_eq!(last.len(), 2);
    assert_eq!(last[0].viewed_at, at("2026-12-18T10:17:00Z"));
    assert_eq!(last[1].status, Some(404));
    assert_eq!(distinct, Some(2));
}

#[laravel::test]
async fn the_functions_of_the_guide_run() {
    let app = app::functions::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
        .create();

    let (slugs, classes, checks) = app
        .scope(async || {
            views().await?;
            let slugs = functions::page_slugs().await?;
            let classes = functions::views_by_status_class().await?;
            let checks = duck::query!(
                "SELECT is_bot('Googlebot/2.1') AND NOT is_bot('Firefox'), parse_version('v12'),
                        next_number() <> next_number()"
            )
            .select_one()
            .await?;
            Ok::<_, duck::Error>((slugs, classes, checks))
        })
        .await
        .unwrap();

    assert_eq!(slugs, ["", "pricing"]);
    assert_eq!(
        classes,
        [("2xx".to_owned(), 1), ("4xx".to_owned(), 1), ("5xx".to_owned(), 1)]
    );
    let checks = checks.unwrap();
    assert_eq!(checks.try_get::<bool>(0), Ok(true));
    assert_eq!(checks.try_get::<i64>(1), Ok(12));
    assert_eq!(checks.try_get::<bool>(2), Ok(true));
}

/// Installs the extensions `app` loads, as `duckdb:extensions:install` does at deploy, so the test
/// runs on a machine that has none yet.
async fn install_extensions(app: ApplicationBuilder) {
    app.for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
        .command("duckdb:extensions:install")
        .await
        .assert_successful();
}

#[laravel::test]
async fn the_search_of_the_guide_runs() {
    let configure = || app::search::configure().with_envs([("DUCKDB_EXTENSIONS", "fts")]);
    install_extensions(configure()).await;
    let app = configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
        .create();

    let (found, titles, renamed, viewed) = app
        .scope(async || {
            duck::query!(
                "INSERT INTO posts VALUES
                     (1, 'Counting page views', 'DuckDB counts the views of every page.'),
                     (2, 'Fast appends', 'Appended rows are written in batches.');
                 INSERT INTO page_views VALUES ('/posts/1', 200, TIMESTAMP '2026-12-18 10:00:00');"
            )
            .unprepared()
            .await?;
            let found = search::find_posts("counting views").await?;
            let titles = search::find_in_titles("fast appends").await?;
            search::rename_post(2, "Batched writes").await?;
            let renamed = search::find_posts("batched").await?;
            let viewed = search::find_viewed_posts("views").await?;
            Ok::<_, duck::Error>((found, titles, renamed, viewed))
        })
        .await
        .unwrap();

    assert_eq!(found.iter().map(|hit| hit.id).collect::<Vec<_>>(), [1]);
    assert_eq!(titles[0].title, "Fast appends");
    assert_eq!(renamed[0].title, "Batched writes");
    assert_eq!(viewed.len(), 1);
    assert_eq!(viewed[0].views, 1);
}

/// A vector of 384 floats, all zero but 1 at `position`.
fn unit(position: usize) -> Vec<f32> {
    let mut vector = vec![0.0; 384];
    vector[position] = 1.0;

    vector
}

#[laravel::test]
async fn the_vector_recipes_of_the_guide_run() {
    install_extensions(app::vectors::configure()).await;
    let app = app::vectors::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
        .create();

    let (nearest, neighbours, indexed) = app
        .scope(async || {
            vectors::store(1, unit(0)).await?;
            let mut close = unit(0);
            close[1] = 0.1;
            vectors::store(2, close).await?;
            vectors::store(3, unit(2)).await?;
            duck::flush().await?;
            let nearest = vectors::similar(unit(0)).await?;
            let neighbours = vectors::similar_to_document(1).await?;
            vectors::load_vector_index().await?;
            let indexed = vectors::similar_with_index(unit(0)).await?;
            Ok::<_, duck::Error>((nearest, neighbours, indexed))
        })
        .await
        .unwrap();

    let ids = |similar: &[vectors::Similar]| similar.iter().map(|row| row.document_id).collect::<Vec<_>>();
    assert_eq!(ids(&nearest), [1, 2, 3]);
    assert!(nearest[0].distance.abs() < 1e-6);
    assert_eq!(ids(&neighbours), [2, 3]);
    assert_eq!(ids(&indexed), [1, 2, 3]);
}
