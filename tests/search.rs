//! Full-text search: `SearchIndex`, `duck::search`, `duck::rebuild_search_index` and
//! `duckdb:search:rebuild`, on DuckDB's `fts` extension.

mod common;
mod hold;

use std::path::Path;
use std::time::Duration;

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, Error, Extension, SearchIndex, Stemmer, Stopwords};

duck::migrations!(fn posts = "tests/fixtures/duckdb/search");

#[derive(Debug, PartialEq, duck::FromRow)]
struct Hit {
    id: i64,
    title: String,
    score: f64,
}

/// A test application on `storage` (`:memory:` or a file), with the posts table and `index`.
fn app(storage: &str, index: SearchIndex) -> Application {
    common::install("fts");
    common::configure_with([("DUCKDB_PATH", storage), ("DUCKDB_EXTENSIONS", "fts")], move |duck| {
        duck.migrations(posts()).search_index(index);
    })
    .create()
}

fn posts_index() -> SearchIndex {
    SearchIndex::table("posts")
        .columns(["title", "body"])
        .stemmer(Stemmer::English)
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Runs SQL that writes, which the test knows succeeds.
macro_rules! sql {
    ($($sql:tt)+) => {
        duck::query!($($sql)+).unprepared().await.unwrap()
    };
}

async fn insert_posts() {
    sql!(
        "INSERT INTO posts VALUES
             (1, 'Cats', 'A cat sleeps on the sofa. Cats sleep a lot.'),
             (2, 'Dogs', 'A dog runs in the park.'),
             (3, 'Pets', 'A cat and a dog live together.')"
    );
}

async fn found(text: &str) -> Vec<i64> {
    duck::search("posts", text)
        .select_as::<Hit>()
        .await
        .unwrap()
        .into_iter()
        .map(|hit| hit.id)
        .collect()
}

#[laravel::test]
async fn search_ranks_the_rows_that_match_best_first() {
    let app = app(":memory:", posts_index());

    let hits = app
        .scope(async || {
            insert_posts().await;
            duck::search("posts", "cat").limit(10).select_as::<Hit>().await
        })
        .await
        .unwrap();

    let ids: Vec<_> = hits.iter().map(|hit| hit.id).collect();
    assert_eq!(ids, [1, 3], "the post about cats first");
    assert!(hits[0].score > hits[1].score);
    assert_eq!(hits[0].title, "Cats");
}

#[laravel::test]
async fn the_index_is_built_from_the_rows_already_in_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.duckdb");
    let before = common::configure_with([("DUCKDB_PATH", path(&file))], |duck| {
        duck.migrations(posts());
    })
    .create();
    before.scope(async || insert_posts().await).await;
    before.scope(async || duck::close().await).await.unwrap();

    let app = app(path(&file), posts_index());
    let ids = app.scope(async || found("dog").await).await;

    assert_eq!(ids, [2, 3]);
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn inserts_appends_and_deletes_keep_the_index_current() {
    let app = app(":memory:", posts_index());

    let (inserted, appended, deleted) = app
        .scope(async || {
            insert_posts().await;
            let inserted = found("park").await;
            duck::append("posts", [(4_i64, "Birds", "A bird sings in the park.")])
                .await
                .unwrap();
            duck::flush().await.unwrap();
            let appended = found("park").await;
            sql!("DELETE FROM posts WHERE id = 2");
            (inserted, appended, found("park").await)
        })
        .await;

    assert_eq!(inserted, [2]);
    assert_eq!(appended.len(), 2);
    assert_eq!(deleted, [4]);
}

#[laravel::test]
async fn an_updated_row_is_found_by_its_new_words_after_a_rebuild() {
    let app = app(":memory:", posts_index());

    let (stale, rebuilt) = app
        .scope(async || {
            insert_posts().await;
            sql!("UPDATE posts SET body = 'A parrot talks.' WHERE id = 2");
            let stale = found("parrot").await;
            duck::rebuild_search_index("posts").await.unwrap();
            (stale, found("parrot").await)
        })
        .await;

    assert!(stale.is_empty(), "DuckDB doesn't follow updates: {stale:?}");
    assert_eq!(rebuilt, [2]);
}

#[laravel::test]
async fn a_manually_refreshed_index_finds_new_rows_after_a_rebuild() {
    let app = app(":memory:", posts_index().manual_refresh());

    let (before, after) = app
        .scope(async || {
            insert_posts().await;
            let before = found("cat").await;
            duck::rebuild_search_index("posts").await.unwrap();
            (before, found("cat").await)
        })
        .await;

    assert!(before.is_empty(), "built on the empty table as it opened");
    assert_eq!(after, [1, 3]);
}

async fn found_running() -> Vec<i64> {
    insert_posts().await;
    found("running").await
}

#[laravel::test]
async fn the_stemmer_folds_word_forms_together() {
    let english = app(":memory:", posts_index());
    let none = app(":memory:", posts_index().stemmer(Stemmer::None));
    let stemmed = english.scope(found_running).await;
    let exact = none.scope(found_running).await;

    assert_eq!(stemmed, [2], "`running` finds `runs`");
    assert!(exact.is_empty(), "{exact:?}");
}

#[laravel::test]
async fn fields_all_terms_and_stopwords_narrow_the_search() {
    let app = app(":memory:", posts_index().stopwords(Stopwords::None));

    let (titles, every, stopword) = app
        .scope(async || {
            insert_posts().await;
            let titles = duck::search("posts", "cat").fields(["title"]).select_as::<Hit>().await;
            let every = duck::search("posts", "cat dog").all_terms().select_as::<Hit>().await;
            let stopword = found("the").await;
            (titles.unwrap(), every.unwrap(), stopword)
        })
        .await;

    assert_eq!(titles.iter().map(|hit| hit.id).collect::<Vec<_>>(), [1]);
    assert_eq!(every.iter().map(|hit| hit.id).collect::<Vec<_>>(), [3]);
    assert_eq!(stopword.len(), 2, "without stopwords `the` is a word: {stopword:?}");
}

#[laravel::test]
async fn the_english_stopwords_and_an_empty_text_find_nothing() {
    let app = app(":memory:", posts_index());

    let (empty_table, stopword, empty_text, symbols) = app
        .scope(async || {
            let empty_table = found("cat").await;
            insert_posts().await;
            (
                empty_table,
                found("the").await,
                found("").await,
                found("'; DROP TABLE posts; --").await,
            )
        })
        .await;

    assert_eq!(empty_table, Vec::<i64>::new());
    assert_eq!(stopword, Vec::<i64>::new(), "`the` is an English stopword");
    assert_eq!(empty_text, Vec::<i64>::new());
    assert!(symbols.is_empty(), "the text is a value, never SQL");
}

#[laravel::test]
async fn a_column_named_score_gives_way_to_the_rank() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.duckdb");
    let before = common::file(&file);
    before
        .scope(async || {
            sql!(
                "CREATE TABLE reviews (id BIGINT NOT NULL, body VARCHAR, score INTEGER);
                 INSERT INTO reviews VALUES (1, 'great coffee', 5);"
            );
            duck::close().await
        })
        .await
        .unwrap();
    common::install("fts");
    let app = common::configure_with([("DUCKDB_PATH", path(&file)), ("DUCKDB_EXTENSIONS", "fts")], |duck| {
        duck.search_index(SearchIndex::table("reviews").columns(["body"]));
    })
    .create();

    let rows = app
        .scope(async || duck::search("reviews", "coffee").select().await)
        .await
        .unwrap();

    assert_eq!(rows[0].column_names(), ["id", "body", "score"]);
    assert!(rows[0].try_get::<f64>("score").unwrap() > 0.0);
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn an_index_without_fts_enabled_stops_the_open() {
    let app = common::configure_with([("DUCKDB_PATH", ":memory:")], |duck| {
        duck.migrations(posts()).search_index(posts_index());
    })
    .create();

    let opened = app.scope(async || found_or_error().await).await;

    assert_eq!(opened, Err(Error::ExtensionNotEnabled(Extension::Fts)));
}

async fn found_or_error() -> duck::Result<Vec<Hit>> {
    duck::search("posts", "cat").select_as::<Hit>().await
}

#[laravel::test]
async fn fts_not_installed_stops_the_open() {
    let empty = tempfile::tempdir().unwrap();
    let app = common::configure_with(
        [
            ("DUCKDB_PATH", ":memory:"),
            ("DUCKDB_EXTENSIONS", "fts"),
            ("DUCKDB_EXTENSION_DIRECTORY", path(empty.path())),
        ],
        |duck| {
            duck.migrations(posts()).search_index(posts_index());
        },
    )
    .create();

    let opened = app.scope(async || found_or_error().await).await;

    assert_eq!(opened, Err(Error::ExtensionNotInstalled(Extension::Fts)));
}

#[laravel::test]
async fn an_index_on_a_missing_table_stops_the_open() {
    let app = app(":memory:", SearchIndex::table("missing").columns(["body"]));

    let opened = app.scope(async || duck::query!("SELECT 1").scalar::<i32>().await).await;

    assert!(
        matches!(&opened, Err(Error::SearchIndex { table, message }) if table == "missing" && message.contains("does not exist")),
        "{opened:?}"
    );
}

#[laravel::test]
async fn a_table_without_an_index_is_not_searched() {
    let app = app(":memory:", posts_index());

    let searched = app.scope(async || duck::search("pages", "cat").select().await).await;
    let rebuilt = app.scope(async || duck::rebuild_search_index("pages").await).await;

    assert_eq!(searched, Err(Error::UnknownSearchIndex("pages".to_owned())));
    assert_eq!(rebuilt, Err(Error::UnknownSearchIndex("pages".to_owned())));
}

#[laravel::test]
async fn a_field_the_index_does_not_have_is_refused() {
    let app = app(":memory:", posts_index());

    let searched = app
        .scope(async || duck::search("posts", "cat").fields(["author"]).select().await)
        .await;

    assert!(
        matches!(&searched, Err(Error::Query(message)) if message.contains("unknown field: author")),
        "{searched:?}"
    );
}

#[laravel::test]
async fn an_open_rebuilds_the_index_only_when_its_definition_changed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.duckdb");
    let manual = || posts_index().manual_refresh();
    let first = app(path(&file), manual());
    first.scope(async || insert_posts().await).await;
    first.scope(async || duck::close().await).await.unwrap();

    let same = app(path(&file), manual());
    let kept = same.scope(async || found("cat").await).await;
    same.scope(async || duck::close().await).await.unwrap();
    let changed = app(path(&file), manual().stemmer(Stemmer::Porter));
    let rebuilt = changed.scope(async || found("cat").await).await;
    changed.scope(async || duck::close().await).await.unwrap();

    assert!(kept.is_empty(), "the same definition isn't built again");
    assert_eq!(rebuilt, [1, 3], "another stemmer builds it again");
}

#[laravel::test]
async fn compaction_keeps_the_index_and_its_triggers() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.duckdb");
    let app = app(path(&file), posts_index());
    app.scope(async || {
        insert_posts().await;
        sql!("INSERT INTO posts SELECT 100 + i, 'filler', 'words ' || i FROM range(20000) t(i)");
        sql!("DELETE FROM posts WHERE id >= 100");
    })
    .await;

    let compacted = app.command("duckdb:compact").await;
    let (kept, inserted) = app
        .scope(async || {
            let kept = found("cat").await;
            sql!("INSERT INTO posts VALUES (5, 'Fish', 'A cat watches the fish.')");
            (kept, found("cat").await)
        })
        .await;

    compacted.assert_successful();
    assert_eq!(kept, [1, 3]);
    assert_eq!(inserted.len(), 3, "the triggers came back: {inserted:?}");
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn the_command_rebuilds_every_index_or_one() {
    let app = app(":memory:", posts_index());
    app.scope(async || {
        insert_posts().await;
        sql!("UPDATE posts SET body = 'A parrot talks.' WHERE id = 2");
    })
    .await;

    let all = app.command("duckdb:search:rebuild").await;
    let one = app.command("duckdb:search:rebuild posts").await;
    let unknown = app.command("duckdb:search:rebuild pages").await;
    let ids = app.scope(async || found("parrot").await).await;

    all.assert_successful()
        .assert_error_output_contains("1 search index rebuilt.");
    one.assert_successful();
    unknown
        .assert_failed()
        .assert_error_output_contains("no DuckDB search index is registered for `pages`");
    assert_eq!(ids, [2]);
}

#[laravel::test]
async fn without_indexes_the_command_says_so() {
    let app = common::memory();

    app.command("duckdb:search:rebuild")
        .await
        .assert_successful()
        .assert_error_output_contains("No DuckDB search indexes are registered.");
}

#[laravel::test]
async fn the_server_rebuilds_an_index_every_interval() {
    let app = app(":memory:", posts_index().rebuild_every(Duration::from_millis(1)));
    app.scope(async || {
        insert_posts().await;
        sql!("UPDATE posts SET body = 'A parrot talks.' WHERE id = 2");
    })
    .await;

    tokio::time::sleep(Duration::from_millis(5)).await;
    app.tick("duckdb-search").await.unwrap();
    let ids = app.scope(async || found("parrot").await).await;

    assert_eq!(ids, [2]);
}

#[laravel::test]
async fn a_fresh_migration_builds_the_index_again() {
    let app = app(":memory:", posts_index());
    app.scope(async || insert_posts().await).await;

    let fresh = app.command("duckdb:migrate:fresh --force").await;
    let ids = app
        .scope(async || {
            sql!("INSERT INTO posts VALUES (9, 'Cat', 'cat')");
            found("cat").await
        })
        .await;

    fresh.assert_successful();
    assert_eq!(ids, [9]);
}

#[laravel::test]
async fn the_command_names_the_process_that_holds_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("held.duckdb");
    let mut holder = hold::hold(&file);
    let app = app(path(&file), posts_index());

    let result = app.command("duckdb:search:rebuild").await;
    drop(holder.stdin.take());
    holder.wait().unwrap();

    result
        .assert_exit_code(1)
        .assert_error_output_contains(&format!("is open in another process (PID {})", holder.id()))
        .assert_error_output_contains("The server keeps the search indexes current itself");
}
