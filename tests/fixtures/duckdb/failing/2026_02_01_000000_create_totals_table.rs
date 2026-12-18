use std::sync::atomic::Ordering;

use laravel_duckdb as duck;

pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(tx, "CREATE TABLE totals (day DATE NOT NULL)").statement().await?;
    if crate::TOTALS_FAIL.load(Ordering::SeqCst) {
        return Err(laravel::Error::msg("the totals are broken"));
    }

    Ok(())
}
