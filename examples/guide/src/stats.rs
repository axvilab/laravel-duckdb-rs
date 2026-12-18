//! `index.md` and `start/first-query.md`: page views in, the top pages out.

use laravel::time::Timestamp;
use laravel_duckdb as duck;

#[derive(duck::IntoRow)]
pub struct PageView {
    pub path: String,
    pub status: Option<i32>,
    pub viewed_at: Timestamp,
}

pub async fn record(path: String, status: i32) -> duck::Result<()> {
    let view = PageView {
        path,
        status: Some(status),
        viewed_at: laravel::now().timestamp(),
    };

    duck::append("page_views", [view]).await
}

#[derive(duck::FromRow)]
pub struct TopPage {
    pub path: String,
    pub views: i64,
}

pub async fn top_pages(since: Timestamp) -> duck::Result<Vec<TopPage>> {
    duck::query!(
        "SELECT path, count(*) AS views FROM page_views
         WHERE viewed_at >= {since}
         GROUP BY path ORDER BY views DESC LIMIT 10"
    )
    .heavy()
    .select_as::<TopPage>()
    .await
}
