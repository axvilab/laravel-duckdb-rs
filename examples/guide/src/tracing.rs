//! `further/tracing.md`.

use laravel::container::Container;
use laravel::foundation::ServiceProvider;
use laravel_duckdb as duck;

pub struct SlowQueriesServiceProvider;

impl ServiceProvider for SlowQueriesServiceProvider {
    async fn boot(&self, _: &Container) -> laravel::Result<()> {
        duck::listen(|query| {
            if query.elapsed.as_millis() > 500 {
                tracing::warn!(connection = %query.connection, sql = %query.sql, "a slow DuckDB query");
            }
        });

        Ok(())
    }
}
