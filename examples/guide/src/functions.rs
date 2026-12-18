//! `guide/functions.md`.

use std::sync::atomic::{AtomicI64, Ordering};

use laravel_duckdb as duck;

pub fn slugify(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}

static NEXT: AtomicI64 = AtomicI64::new(1);

pub fn next_number() -> i64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub async fn page_slugs() -> duck::Result<Vec<String>> {
    let rows = duck::query!("SELECT DISTINCT slugify(path) AS slug FROM page_views ORDER BY slug")
        .select()
        .await?;

    rows.iter().map(|row| row.try_get("slug")).collect()
}

pub async fn views_by_status_class() -> duck::Result<Vec<(String, i64)>> {
    let rows = duck::query!(
        "SELECT status_class(status) AS class, count(*) AS views FROM page_views GROUP BY class ORDER BY class"
    )
    .select()
    .await?;

    rows.iter()
        .map(|row| Ok((row.try_get("class")?, row.try_get("views")?)))
        .collect()
}
