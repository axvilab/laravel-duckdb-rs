//! `guide/transactions.md`.

use laravel::time::civil::Date;
use laravel_duckdb as duck;

pub async fn rebuild(day: Date) -> laravel::Result<u64> {
    let rebuilt = duck::transaction(async |tx| {
        duck::query!(tx, "DELETE FROM daily_views WHERE day = {day}")
            .execute()
            .await?;
        let rows = duck::query!(
            tx,
            "INSERT INTO daily_views SELECT {day}, count(*) FROM page_views WHERE CAST(viewed_at AS DATE) = {day}"
        )
        .execute()
        .await?;
        Ok(rows)
    })
    .await?;

    Ok(rebuilt)
}

pub async fn count(day: Date) -> laravel::Result<()> {
    duck::transaction_with_attempts(3, async |tx| {
        duck::query!(tx, "UPDATE daily_views SET views = views + 1 WHERE day = {day}")
            .execute()
            .await?;
        Ok(())
    })
    .await?;

    Ok(())
}
