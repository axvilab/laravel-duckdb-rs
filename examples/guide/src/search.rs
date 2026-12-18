//! `guide/search.md`.

use laravel::time::ToSpan;
use laravel_duckdb::{self as duck, SearchIndex, Stemmer, Stopwords};

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct PostHit {
    pub id: i64,
    pub title: String,
    pub score: f64,
}

pub async fn find_posts(text: &str) -> duck::Result<Vec<PostHit>> {
    duck::search("posts", text).limit(20).select_as::<PostHit>().await
}

pub async fn find_in_titles(text: &str) -> duck::Result<Vec<PostHit>> {
    duck::search("posts", text)
        .fields(["title"])
        .all_terms()
        .limit(20)
        .select_as::<PostHit>()
        .await
}

pub async fn rename_post(id: i64, title: &str) -> duck::Result<()> {
    duck::query!("UPDATE posts SET title = {title} WHERE id = {id}")
        .execute()
        .await?;

    duck::rebuild_search_index("posts").await
}

pub fn every_setting() -> SearchIndex {
    SearchIndex::table("posts")
        .id("id")
        .columns(["title", "body"])
        .stemmer(Stemmer::French)
        .stopwords(Stopwords::table("french_stopwords"))
        .ignore("(\\.|[^a-zàâäçéèêëîïôöùûüÿœæ])+")
        .keep_accents()
        .rebuild_every(1.hour())
}

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct ViewedHit {
    pub id: i64,
    pub score: f64,
    pub views: i64,
}

pub async fn find_viewed_posts(text: &str) -> duck::Result<Vec<ViewedHit>> {
    duck::query!(
        "SELECT hits.id, hits.score, count(page_views.path) AS views
         FROM (
             SELECT id, fts_main_posts.match_bm25(id, {text}) AS score FROM posts
         ) hits
         LEFT JOIN page_views ON page_views.path = '/posts/' || hits.id
         WHERE hits.score IS NOT NULL
         GROUP BY hits.id, hits.score
         ORDER BY hits.score DESC
         LIMIT 20"
    )
    .select_as::<ViewedHit>()
    .await
}
