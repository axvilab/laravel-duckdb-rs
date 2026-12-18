use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(tx, "CREATE TABLE stats_sessions (id UUID PRIMARY KEY, started_at TIMESTAMP NOT NULL)")
        .statement()
        .await?;

    Ok(())
}
