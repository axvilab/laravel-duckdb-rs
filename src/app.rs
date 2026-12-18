//! Registration: `Application::configure().duckdb()`, and the ticks that make the server the
//! process that owns the DuckDB files.

use std::time::Duration;

use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::{ApplicationBuilder, Host, ServiceProvider};

use crate::manager::{Manager, manager};
use crate::{DuckDbConfig, Error, Result};

/// Adds DuckDB to an application.
pub trait RegistersDuckDb {
    /// Reads [`DuckDbConfig`] from the environment and makes the server the process that owns
    /// the DuckDB files: it opens them as soon as it starts, and checkpoints and closes them
    /// when it stops.
    ///
    /// ```no_run
    /// use laravel::Application;
    /// use laravel_duckdb::RegistersDuckDb;
    ///
    /// # let _ =
    /// Application::configure().duckdb()
    /// # ;
    /// ```
    #[must_use]
    fn duckdb(self) -> Self;
}

impl RegistersDuckDb for ApplicationBuilder {
    fn duckdb(self) -> Self {
        self.with_providers(|providers| {
            providers.add(DuckDbServiceProvider);
        })
    }
}

struct DuckDbServiceProvider;

/// How often the server tries again to open a file another process held when it started.
const OPEN_EVERY: Duration = Duration::from_secs(60);

/// The close tick never comes due on its own: it runs once, as the server stops.
const NEVER: Duration = Duration::from_hours(10 * 365 * 24);

impl ServiceProvider for DuckDbServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(DuckDbConfig::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config().section::<DuckDbConfig>().clone();
        let base_path = app.config().app.base_path.clone();
        app.instance(Manager::new(config, base_path));

        app.ticks()
            .every(OPEN_EVERY, async || Ok(open().await?))
            .name("duckdb-open")
            .immediately()
            .when(Host::is_server);
        app.ticks()
            .every(NEVER, async || Ok(close().await?))
            .name("duckdb-close")
            .when(Host::is_server)
            .run_on_shutdown();
    }
}

/// Opens every connection, so the server holds its files from the start.
async fn open() -> Result<()> {
    let manager = manager().await?;
    for name in manager.connections() {
        manager.database(name).await?;
    }

    Ok(())
}

/// Checkpoints and closes every open connection of the application. Queries after it fail with
/// [`Error::Closed`].
///
/// The server does this by itself as it stops. A console command that wrote to DuckDB calls it
/// before it ends, so the next process to open the file doesn't replay the write-ahead log.
///
/// # Errors
///
/// Returns the first error of a checkpoint or close.
pub async fn close() -> Result<()> {
    manager().await?.close().await
}

/// Whether this process owns the default connection's file: it opens the connection when it
/// isn't open yet, and answers `false` when another process holds the file.
///
/// A command uses it to choose between working on the file itself and leaving the work to the
/// server.
///
/// # Errors
///
/// Returns the error of an open that failed for another reason than the lock.
pub async fn is_owner() -> Result<bool> {
    let manager = manager().await?;
    match manager.database(manager.default_connection()).await {
        Ok(_) => Ok(true),
        Err(Error::Locked { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}
