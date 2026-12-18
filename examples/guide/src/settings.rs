//! `reference/settings.md`.

use std::time::Duration;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel_duckdb::{AccessMode, ByteSize, ConnectionConfig, DuckDbConfig};

pub fn configure() -> ApplicationBuilder {
    Application::configure().with_config(|config, _| {
        config.section_mut::<DuckDbConfig>().add_connection(
            "archive",
            ConnectionConfig::file("storage/app/archive.duckdb")
                .access_mode(AccessMode::ReadOnly)
                .memory_limit(ByteSize::gigabytes(2))
                .query_timeout(Duration::from_secs(30)),
        );
    })
}
