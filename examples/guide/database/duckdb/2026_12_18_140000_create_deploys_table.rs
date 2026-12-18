use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE deploys (
            version VARCHAR NOT NULL,
            deployed_at TIMESTAMP NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
