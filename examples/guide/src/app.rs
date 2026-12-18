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

/// `guide/functions.md`.
pub mod functions {
    use laravel::Application;
    use laravel::foundation::ApplicationBuilder;
    use laravel_duckdb::RegistersDuckDb;

    use super::duck_migrations;
    use crate::functions::{next_number, slugify};

    pub fn configure() -> ApplicationBuilder {
        Application::configure().duckdb(|duck| {
            duck.migrations(duck_migrations())
                .function("slugify", slugify)
                .function("is_bot", |agent: &str| agent.to_lowercase().contains("bot"))
                .function("status_class", |status: i32| format!("{}xx", status / 100))
                .function("parse_version", |text: &str| {
                    text.trim_start_matches('v').parse::<i64>()
                })
                .volatile_function("next_number", next_number);
        })
    }
}

/// `guide/search.md`.
pub mod search {
    use laravel::Application;
    use laravel::foundation::ApplicationBuilder;
    use laravel_duckdb::{RegistersDuckDb, SearchIndex, Stemmer};

    use super::duck_migrations;

    pub fn configure() -> ApplicationBuilder {
        Application::configure().duckdb(|duck| {
            duck.migrations(duck_migrations()).search_index(
                SearchIndex::table("posts")
                    .columns(["title", "body"])
                    .stemmer(Stemmer::English),
            );
        })
    }
}

/// `guide/vectors.md`.
pub mod vectors {
    use laravel::Application;
    use laravel::foundation::ApplicationBuilder;
    use laravel_duckdb::{ConnectionConfig, DuckDbConfig, Extension, RegistersDuckDb};

    use super::duck_migrations;

    pub fn configure() -> ApplicationBuilder {
        Application::configure()
            .duckdb(|duck| {
                duck.migrations(duck_migrations());
            })
            .with_config(|config, _| {
                config
                    .section_mut::<DuckDbConfig>()
                    .add_connection("vectors", ConnectionConfig::memory().extension(Extension::Vss));
            })
    }
}
