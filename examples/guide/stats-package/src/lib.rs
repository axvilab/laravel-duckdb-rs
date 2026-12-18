//! `guide/migrations.md`: a package that brings DuckDB migrations of its own.

use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use laravel_duckdb::DuckDbRegistrar;

laravel_duckdb::migrations!(fn stats_migrations = "database/duckdb");

pub struct StatsServiceProvider;

impl ServiceProvider for StatsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.duckdb().migrations(stats_migrations());
    }
}
