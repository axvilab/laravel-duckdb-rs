use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE document_embeddings (
            document_id BIGINT NOT NULL,
            embedding FLOAT[384] NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
