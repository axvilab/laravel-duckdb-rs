//! `guide/exports.md`.

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::time::Timestamp;
use laravel_duckdb::{self as duck, DuckDbConfig, Format};

pub async fn export(since: Timestamp) -> duck::Result<u64> {
    let rows = duck::export(
        duck::query!("SELECT * FROM page_views WHERE viewed_at >= {since}"),
        "storage/app/exports/page-views.parquet",
        Format::Parquet,
    )
    .await?;

    Ok(rows)
}

pub fn configure() -> ApplicationBuilder {
    Application::configure().with_config(|config, _| {
        config.section_mut::<DuckDbConfig>().allow_directory("storage/reports");
    })
}

pub async fn archived() -> duck::Result<Vec<duck::Row>> {
    let months = duck::query!(
        "SELECT year, month, count(*) AS orders, sum(total) AS total
         FROM read_parquet('storage/archive/orders/**/*.parquet', hive_partitioning = true)
         GROUP BY ALL ORDER BY ALL"
    )
    .heavy()
    .select()
    .await?;

    Ok(months)
}
