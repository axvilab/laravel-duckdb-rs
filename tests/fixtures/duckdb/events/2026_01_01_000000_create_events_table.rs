use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(tx, "CREATE TABLE events (path VARCHAR NOT NULL, visited_at TIMESTAMP NOT NULL)")
        .statement()
        .await?;
    // A query without the transaction joins it.
    duck::query!("INSERT INTO events VALUES ('/', TIMESTAMP '2026-01-01 00:00:00')")
        .execute()
        .await?;

    Ok(())
}
