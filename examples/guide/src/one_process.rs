//! `guide/one-process.md`: work on the file from a command, and in the server.

use std::time::Duration;

use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::foundation::{Host, ServiceProvider};
use laravel_duckdb as duck;

/// Rebuild the daily views from the page views.
#[derive(clap::Parser)]
#[command(name = "stats:rebuild")]
pub struct RebuildStats;

#[laravel::console::command]
impl RebuildStats {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if !duck::is_owner().await? {
            console.error("The server holds the DuckDB file; it rebuilds the daily views itself.");
            return Ok(1);
        }
        rebuild_daily_views().await?;
        duck::close().await?;

        Ok(0)
    }
}

pub async fn rebuild_daily_views() -> duck::Result<()> {
    duck::query!(
        "INSERT OR REPLACE INTO daily_views
         SELECT CAST(viewed_at AS DATE), count(*) FROM page_views GROUP BY ALL"
    )
    .execute()
    .await?;

    Ok(())
}

pub struct StatsServiceProvider;

impl ServiceProvider for StatsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.ticks()
            .every(Duration::from_mins(10), async || Ok(rebuild_daily_views().await?))
            .name("stats:rebuild")
            .when(Host::is_server);
    }
}
