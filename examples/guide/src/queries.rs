//! `guide/queries.md`.

use laravel::time::Timestamp;
use laravel_duckdb as duck;
use laravel_duckdb::{Decode, Encode, Param, Result, Row};

pub struct Filter {
    pub status: i32,
}

type Rows = Vec<Row>;

pub async fn bindings(path: &str, paths: &[&str], filter: &Filter) -> duck::Result<(Rows, Rows, Rows, Rows)> {
    let one = duck::query!("SELECT * FROM page_views WHERE path = {path}")
        .select()
        .await?;
    let many = duck::query!("SELECT * FROM page_views WHERE path IN ({...paths})")
        .select()
        .await?;
    let failed = duck::query!("SELECT * FROM page_views WHERE status = {filter.status}")
        .select()
        .await?;
    let structs = duck::query!("SELECT {{'path': path}} AS item FROM page_views")
        .select()
        .await?;

    Ok((one, many, failed, structs))
}

#[derive(duck::FromRow)]
pub struct PathStats {
    pub path: String,
    #[db(rename = "views")]
    pub count: i64,
    pub last_status: Option<i32>,
    #[db(json)]
    pub statuses: Vec<i32>,
}

pub async fn path_stats() -> duck::Result<Vec<PathStats>> {
    duck::query!(
        "SELECT path, count(*) AS views, max(status) AS last_status,
                to_json(list(DISTINCT status ORDER BY status)) AS statuses
         FROM page_views GROUP BY path ORDER BY path"
    )
    .select_as::<PathStats>()
    .await
}

pub async fn rows() -> duck::Result<Option<(String, i64)>> {
    let row = duck::query!("SELECT path, count(*) AS views FROM page_views GROUP BY path LIMIT 1")
        .select_one()
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let path: String = row.try_get("path")?;
    let views: i64 = row.try_get(1)?;

    Ok(Some((path, views)))
}

pub async fn scalars() -> duck::Result<(Option<i64>, Option<Option<Timestamp>>)> {
    let total = duck::query!("SELECT count(*) FROM page_views").scalar::<i64>().await?;
    let latest = duck::query!("SELECT max(viewed_at) FROM page_views")
        .scalar::<Option<Timestamp>>()
        .await?;

    Ok((total, latest))
}

pub async fn writes() -> duck::Result<u64> {
    let deleted = duck::query!("DELETE FROM page_views WHERE status = 404")
        .execute()
        .await?;
    duck::query!("CREATE OR REPLACE VIEW errors AS SELECT * FROM page_views WHERE status >= 500")
        .statement()
        .await?;
    duck::query!(
        "CREATE SCHEMA IF NOT EXISTS reports;
         CREATE TABLE IF NOT EXISTS reports.weekly (week DATE, views BIGINT);"
    )
    .unprepared()
    .await?;

    Ok(deleted)
}

pub async fn named() -> duck::Result<Option<i64>> {
    let archived = duck::query!(duck::connection("archive")?, "SELECT count(*) FROM page_views")
        .scalar::<i64>()
        .await?;

    Ok(archived)
}

pub struct Path(pub String);

impl Encode for Path {
    fn encode(&self) -> Param {
        self.0.encode()
    }
}

impl Decode for Path {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        String::decode(row, index).map(Path)
    }
}

pub struct ViewFilters {
    pub min_status: Option<i32>,
    pub paths: Vec<String>,
    pub sort: String,
    pub descending: bool,
}

#[derive(duck::FromRow)]
pub struct View {
    pub path: String,
    pub status: i32,
    pub viewed_at: Timestamp,
}

pub async fn filtered_views(filters: &ViewFilters) -> duck::Result<Vec<View>> {
    let mut query = duck::QueryBuilder::new("SELECT path, status, viewed_at FROM page_views WHERE true");
    if let Some(min_status) = filters.min_status {
        query.push(" AND status >= ").push_bind(min_status);
    }
    if !filters.paths.is_empty() {
        query.push(" AND path IN (").push_bind_list(&filters.paths).push(")");
    }
    query
        .push(" ORDER BY ")
        .push_column(&filters.sort, &["path", "status", "viewed_at"])?;
    query.push(if filters.descending { " DESC" } else { " ASC" });

    query.build().select_as::<View>().await
}
