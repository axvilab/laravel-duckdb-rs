use laravel_duckdb as duck;

pub async fn migrate(db: &duck::Connection) -> laravel::Result<()> {
    duck::query!(db, "CREATE OR REPLACE VIEW daily AS SELECT CAST(visited_at AS DATE) AS day, count(*) AS hits FROM events GROUP BY day")
        .statement()
        .await?;

    Ok(())
}
