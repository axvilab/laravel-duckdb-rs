//! `guide/appends.md`.

use std::num::NonZeroUsize;
use std::time::Duration;

use laravel::time::civil::Date;
use laravel_duckdb::{self as duck, ConnectionConfig};

use crate::stats::PageView;

pub async fn append_and_flush(views: Vec<PageView>) -> duck::Result<()> {
    duck::append("page_views", views).await?;
    duck::flush().await?;

    Ok(())
}

pub async fn tuples(day: Date) -> duck::Result<()> {
    duck::append("daily_views", [(day, 120_i64)]).await?;

    Ok(())
}

pub async fn named(views: Vec<PageView>) -> duck::Result<()> {
    duck::connection("archive")?.append("page_views", views).await?;

    Ok(())
}

pub fn settings() -> ConnectionConfig {
    ConnectionConfig::file("storage/app/analytics.duckdb")
        .flush_every(Duration::from_millis(250))
        .flush_rows(NonZeroUsize::new(50_000).unwrap())
        .queue_rows(NonZeroUsize::new(500_000).unwrap())
}
