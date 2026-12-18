//! `guide/time-series.md`.

use laravel::time::{Span, Timestamp};
use laravel_duckdb as duck;

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct Bucket {
    pub bucket: Timestamp,
    pub views: i64,
}

pub async fn views_per_bucket(every: Span, since: Timestamp) -> duck::Result<Vec<Bucket>> {
    duck::query!(
        "SELECT time_bucket({every}, viewed_at) AS bucket, count(*) AS views
         FROM page_views
         WHERE viewed_at >= {since}
         GROUP BY bucket
         ORDER BY bucket"
    )
    .select_as::<Bucket>()
    .await
}

pub async fn views_without_gaps(every: Span, from: Timestamp, to: Timestamp) -> duck::Result<Vec<Bucket>> {
    duck::query!(
        "WITH buckets AS (
             SELECT range AS bucket FROM range(time_bucket({every}, {from}), {to}, {every})
         ),
         counted AS (
             SELECT time_bucket({every}, viewed_at) AS bucket, count(*) AS views
             FROM page_views
             WHERE viewed_at >= {from} AND viewed_at < {to}
             GROUP BY bucket
         )
         SELECT bucket, coalesce(views, 0) AS views
         FROM buckets LEFT JOIN counted USING (bucket)
         ORDER BY bucket"
    )
    .select_as::<Bucket>()
    .await
}

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct ReleaseErrors {
    pub version: String,
    pub errors: i64,
}

pub async fn errors_per_release() -> duck::Result<Vec<ReleaseErrors>> {
    duck::query!(
        "SELECT deploys.version, count(*) AS errors
         FROM page_views
         ASOF JOIN deploys ON page_views.viewed_at >= deploys.deployed_at
         WHERE page_views.status >= 500
         GROUP BY deploys.version
         ORDER BY deploys.version"
    )
    .select_as::<ReleaseErrors>()
    .await
}

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct Statuses {
    pub path: String,
    #[db(rename = "200")]
    pub ok: i64,
    #[db(rename = "404")]
    pub not_found: i64,
    #[db(rename = "500")]
    pub failed: i64,
}

pub async fn statuses_per_path() -> duck::Result<Vec<Statuses>> {
    duck::query!("PIVOT page_views ON status IN (200, 404, 500) USING count(*) GROUP BY path ORDER BY path")
        .select_as::<Statuses>()
        .await
}

#[derive(Debug, PartialEq, duck::FromRow)]
pub struct LastView {
    pub path: String,
    pub status: Option<i32>,
    pub viewed_at: Timestamp,
}

pub async fn last_view_per_path() -> duck::Result<Vec<LastView>> {
    duck::query!(
        "SELECT path, status, viewed_at
         FROM page_views
         QUALIFY row_number() OVER (PARTITION BY path ORDER BY viewed_at DESC) = 1
         ORDER BY path"
    )
    .select_as::<LastView>()
    .await
}

pub async fn distinct_paths(since: Timestamp) -> duck::Result<Option<i64>> {
    duck::query!("SELECT approx_count_distinct(path) FROM page_views WHERE viewed_at >= {since}")
        .heavy()
        .scalar::<i64>()
        .await
}
