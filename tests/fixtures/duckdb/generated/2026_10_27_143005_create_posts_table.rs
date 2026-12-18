use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE posts (
            id BIGINT NOT NULL,
            created_at TIMESTAMP NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
