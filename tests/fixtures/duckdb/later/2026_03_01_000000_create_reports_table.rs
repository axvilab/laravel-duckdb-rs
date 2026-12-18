use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(tx, "CREATE TABLE reports (day DATE NOT NULL)").statement().await?;

    Ok(())
}
