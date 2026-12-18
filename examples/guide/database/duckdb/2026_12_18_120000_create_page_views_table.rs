use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE page_views (
            path VARCHAR NOT NULL,
            status INTEGER,
            viewed_at TIMESTAMP NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
