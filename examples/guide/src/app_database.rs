//! `guide/app-database.md`.

use laravel_duckdb::{self as duck, ConnectionConfig, Extension};

pub async fn orders_and_views() -> duck::Result<Vec<duck::Row>> {
    let rows = duck::query!(
        "SELECT o.status, count(*) AS orders, count(v.path) AS views
         FROM app.orders o LEFT JOIN page_views v ON v.path = '/orders/' || o.id
         GROUP BY o.status"
    )
    .heavy()
    .select()
    .await?;

    Ok(rows)
}

pub async fn attach_now() -> duck::Result<()> {
    duck::attach_app_database().await?;

    Ok(())
}

pub fn settings() -> ConnectionConfig {
    ConnectionConfig::file("storage/app/analytics.duckdb")
        .extension(Extension::Postgres)
        .attach_app_database()
}
