use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE posts (
            id BIGINT NOT NULL,
            title VARCHAR NOT NULL,
            body VARCHAR NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
