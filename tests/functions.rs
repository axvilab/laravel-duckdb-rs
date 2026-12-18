mod common;

use std::sync::atomic::{AtomicI64, Ordering};

use jiff::{SignedDuration, Timestamp};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDb, DuckDbConfig, Error};

fn slugify(title: &str) -> String {
    title.trim().to_lowercase().replace(' ', "-")
}

/// A test application in memory whose DuckDB registers what `configure` does.
fn with(configure: impl FnOnce(&mut DuckDb) + 'static) -> ApplicationBuilder {
    common::configure_with([("DUCKDB_PATH", ":memory:")], configure)
}

fn functions() -> Application {
    with(|duck| {
        duck.function("slugify", slugify)
            .function("add", |a: i64, b: i64| a + b)
            .function("half", |n: i32| f64::from(n) / 2.0)
            .function("negate", |yes: bool| !yes)
            .function("shout", |text: String| text.to_uppercase())
            .function("later", |at: Timestamp, seconds: i64| {
                at + SignedDuration::from_secs(seconds)
            })
            .function("clamp", |n: f64, low: f64, high: f64| n.clamp(low, high))
            .function("join_four", |a: &str, b: &str, c: &str, d: &str| {
                format!("{a}{b}{c}{d}")
            })
            .function("positive", |n: i64| (n > 0).then_some(n))
            .function("parse_int", |text: &str| text.parse::<i64>())
            .function("boom", |_: i64| -> i64 { panic!("boom") });
    })
    .create()
}

#[laravel::test(app = functions)]
async fn sql_calls_rust_functions_on_the_readers_and_the_writer() {
    duck::query!("CREATE TABLE posts (title VARCHAR, slug VARCHAR)")
        .statement()
        .await
        .unwrap();
    duck::query!("INSERT INTO posts (title) VALUES ('Hello World'), ('DuckDB in Rust')")
        .execute()
        .await
        .unwrap();

    let updated = duck::query!("UPDATE posts SET slug = slugify(title)")
        .execute()
        .await
        .unwrap();
    let quick = duck::query!("SELECT string_agg(slug, ',' ORDER BY slug) FROM posts")
        .scalar::<String>()
        .await
        .unwrap();
    let title = " Big Report ";
    let heavy = duck::query!("SELECT slugify({title})").heavy().scalar::<String>().await;
    let in_transaction = duck::transaction(async |tx| {
        Ok(duck::query!(tx, "SELECT slugify('In A Transaction')")
            .scalar::<String>()
            .await?)
    })
    .await
    .unwrap();

    assert_eq!(updated, 2);
    assert_eq!(quick.as_deref(), Some("duckdb-in-rust,hello-world"));
    assert_eq!(heavy, Ok(Some("big-report".to_owned())));
    assert_eq!(in_transaction.as_deref(), Some("in-a-transaction"));
}

#[derive(Debug, PartialEq, duck::FromRow)]
struct Results {
    added: i64,
    halved: f64,
    negated: bool,
    shouted: String,
    later: Timestamp,
    clamped: f64,
    joined: String,
}

#[laravel::test(app = functions)]
async fn functions_take_and_return_the_common_types() {
    let at: Timestamp = "2026-12-18T10:00:00Z".parse().unwrap();

    let results = duck::query!(
        "SELECT add(2, 3) AS added, half(5) AS halved, negate(false) AS negated, shout('hi') AS shouted,
                later({at}, 90) AS later, clamp(12.5, 0, 10) AS clamped, join_four('a', 'b', 'c', 'd') AS joined"
    )
    .select_one_as::<Results>()
    .await
    .unwrap();

    assert_eq!(
        results,
        Some(Results {
            added: 5,
            halved: 2.5,
            negated: true,
            shouted: "HI".to_owned(),
            later: "2026-12-18T10:01:30Z".parse().unwrap(),
            clamped: 10.0,
            joined: "abcd".to_owned(),
        })
    );
}

#[laravel::test(app = functions)]
async fn null_arguments_and_none_return_null() {
    let rows = duck::query!(
        "SELECT add(n, 1) AS added, positive(n) AS positive FROM (VALUES (1), (NULL), (-1)) t(n) ORDER BY n NULLS LAST"
    )
    .select()
    .await
    .unwrap();
    let read = |column: &str| -> Vec<Option<i64>> { rows.iter().map(|row| row.try_get(column).unwrap()).collect() };

    assert_eq!(read("added"), [Some(0), Some(2), None]);
    assert_eq!(read("positive"), [None, Some(1), None]);
}

#[laravel::test(app = functions)]
async fn an_error_or_a_panic_fails_only_its_query() {
    let parsed = duck::query!("SELECT sum(parse_int(n)) FROM (VALUES ('1'), ('2')) t(n)")
        .scalar::<i64>()
        .await;
    let invalid = duck::query!("SELECT parse_int('two')").scalar::<i64>().await;
    let panicked = duck::query!("SELECT boom(1)").scalar::<i64>().await;
    let after = duck::query!("SELECT add(1, 1)").scalar::<i64>().await;

    assert_eq!(parsed, Ok(Some(3)));
    let Err(Error::Query(message)) = invalid else {
        panic!("expected the function's error, got {invalid:?}");
    };
    assert!(message.contains("invalid digit"), "{message}");
    let Err(Error::Query(message)) = panicked else {
        panic!("expected the panic as an error, got {panicked:?}");
    };
    assert!(message.contains("boom"), "{message}");
    assert_eq!(after, Ok(Some(2)), "the connection still works");
}

#[laravel::test]
async fn a_volatile_function_runs_for_every_row() {
    static NEXT: AtomicI64 = AtomicI64::new(0);
    let app = with(|duck| {
        duck.volatile_function("next_id", || NEXT.fetch_add(1, Ordering::SeqCst));
    })
    .create();

    let distinct = app
        .scope(async || {
            duck::query!("SELECT count(DISTINCT next_id()) FROM range(5)")
                .scalar::<i64>()
                .await
        })
        .await;

    assert_eq!(distinct, Ok(Some(5)));
}

#[laravel::test]
async fn every_connection_has_the_functions() {
    let app = with(|duck| {
        duck.function("slugify", slugify);
    })
    .with_config(|config, _| {
        config
            .section_mut::<DuckDbConfig>()
            .add_connection("archive", ConnectionConfig::memory());
    })
    .create();

    let archived = app
        .scope(async || {
            duck::query!(duck::connection("archive")?, "SELECT slugify('From The Archive')")
                .scalar::<String>()
                .await
        })
        .await;

    assert_eq!(archived, Ok(Some("from-the-archive".to_owned())));
}

#[laravel::test]
async fn a_file_reopened_registers_the_functions_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("functions.duckdb");
    let open = || {
        common::configure_with([("DUCKDB_PATH", path.to_str().unwrap())], |duck| {
            duck.function("slugify", slugify);
        })
        .create()
    };
    let first = open()
        .scope(async || {
            let slug = duck::query!("SELECT slugify('First Open')").scalar::<String>().await;
            duck::close().await.unwrap();
            slug
        })
        .await;

    let second = open()
        .scope(async || {
            let slug = duck::query!("SELECT slugify('Second Open')").scalar::<String>().await;
            duck::close().await.unwrap();
            slug
        })
        .await;

    assert_eq!(first, Ok(Some("first-open".to_owned())));
    assert_eq!(second, Ok(Some("second-open".to_owned())));
}

#[laravel::test]
async fn a_bad_or_repeated_name_stops_the_database_from_opening() {
    let bad = with(|duck| {
        duck.function("drop table", slugify);
    })
    .create();
    let twice = with(|duck| {
        duck.function("slugify", slugify).function("slugify", |n: i64| n);
    })
    .create();

    let bad = bad.scope(async || duck::query!("SELECT 1").select().await).await;
    let twice = twice.scope(async || duck::query!("SELECT 1").select().await).await;

    let Err(Error::Query(message)) = bad else {
        panic!("expected the name's error, got {bad:?}");
    };
    assert!(
        message.contains("`drop table` can't name a DuckDB function"),
        "{message}"
    );
    assert_eq!(
        twice,
        Err(Error::Query(
            "the DuckDB function `slugify` is registered twice".to_owned()
        ))
    );
}
