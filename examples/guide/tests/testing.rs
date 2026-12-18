//! `further/testing.md`.

use std::sync::{Arc, Mutex};

use guide::{app, stats};
use laravel::foundation::ApplicationBuilder;
use laravel::time::Timestamp;
use laravel_duckdb::{self as duck, RegistersDuckDb};

fn configure() -> ApplicationBuilder {
    app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .refresh_duckdb()
}

#[laravel::test]
async fn a_page_view_shows_in_the_top_pages() {
    let app = configure().create();

    let top = app
        .scope(async || {
            stats::record("/pricing".to_owned(), 200).await?;
            duck::flush().await?;
            stats::top_pages(Timestamp::UNIX_EPOCH).await
        })
        .await
        .unwrap();

    assert_eq!(top[0].path, "/pricing");
    assert_eq!(top[0].views, 1);
}

#[laravel::test]
async fn the_top_pages_take_one_query() {
    let app = configure().create();

    let queries = app
        .scope(async || {
            let queries = Arc::new(Mutex::new(Vec::new()));
            let heard = Arc::clone(&queries);
            duck::listen(move |query| heard.lock().unwrap().push(query.sql.clone()));
            stats::top_pages(Timestamp::UNIX_EPOCH).await.unwrap();
            queries
        })
        .await;

    assert_eq!(queries.lock().unwrap().len(), 1);
}
