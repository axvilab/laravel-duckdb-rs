//! `start/installation.md`: the application with DuckDB.

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel_duckdb::RegistersDuckDb;

laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb");

pub fn configure() -> ApplicationBuilder {
    Application::configure().duckdb(|duck| {
        duck.migrations(duck_migrations());
    })
}

/// `guide/retention.md`.
pub mod retention {
    use laravel::Application;
    use laravel::foundation::ApplicationBuilder;
    use laravel::time::ToSpan;
    use laravel_duckdb::{RegistersDuckDb, Retention};

    use super::duck_migrations;

    pub fn configure() -> ApplicationBuilder {
        Application::configure().duckdb(|duck| {
            duck.migrations(duck_migrations())
                .retention(Retention::table("page_views").column("viewed_at").keep(90.days()))
                .retention(Retention::table("errors").keep(7.days()).every(10.minutes()))
                .compaction(1.week());
        })
    }
}
