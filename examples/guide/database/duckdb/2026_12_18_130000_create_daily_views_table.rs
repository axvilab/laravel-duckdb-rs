use laravel_duckdb as duck;

pub async fn migrate(db: &duck::Connection) -> laravel::Result<()> {
    duck::query!(db, "CREATE TABLE daily_views (day DATE PRIMARY KEY, views BIGINT NOT NULL)")
        .statement()
        .await?;
    duck::query!(
        db,
        "INSERT INTO daily_views SELECT CAST(viewed_at AS DATE), count(*) FROM page_views GROUP BY ALL"
    )
    .execute()
    .await?;

    Ok(())
}
