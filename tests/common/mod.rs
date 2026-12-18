//! A test application with DuckDB, and slow SQL to cancel.

#![allow(dead_code, reason = "each test file uses some of the helpers")]

use std::path::Path;

use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDb, DuckDbConfig, Query, RegistersDuckDb};

/// A query that runs for minutes, until it's cancelled.
pub fn slow() -> Query<'static> {
    duck::query!("SELECT sum(hash(i)) FROM range(1000000000000) t(i)")
}

/// A write that holds the writer for minutes, until it's cancelled.
pub fn slow_write() -> Query<'static> {
    duck::query!("CREATE TABLE slow AS SELECT sum(hash(i)) AS x FROM range(1000000000000) t(i)")
}

/// A test application whose DuckDB settings come from `envs`.
pub fn configure<const N: usize>(envs: [(&str, &str); N]) -> ApplicationBuilder {
    configure_with(envs, |_| {})
}

/// A test application whose DuckDB settings come from `envs`, and which registers on DuckDB what
/// `configure` does.
pub fn configure_with<const N: usize>(
    envs: [(&str, &str); N],
    configure: impl FnOnce(&mut DuckDb) + 'static,
) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .duckdb(configure)
        .with_envs([("DUCKDB_THREADS", "2")])
        .with_envs(envs)
}

/// A test application with an in-memory database.
pub fn memory() -> Application {
    configure([("DUCKDB_PATH", ":memory:")]).create()
}

/// A test application with the database in `path`.
pub fn file(path: &Path) -> Application {
    configure([("DUCKDB_PATH", path.to_str().expect("the path is UTF-8"))]).create()
}

/// A test application whose default connection is `connection`.
pub fn with_default(connection: ConnectionConfig) -> ApplicationBuilder {
    configure([]).with_config(move |config, _| {
        config.section_mut::<DuckDbConfig>().add_connection(
            "default",
            connection.threads(std::num::NonZeroUsize::MIN.saturating_add(1)),
        );
    })
}
