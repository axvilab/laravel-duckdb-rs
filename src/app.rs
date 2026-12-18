//! Registration: `Application::configure().duckdb(..)`, the [`DuckDb`] builder that the
//! application and packages register migrations on, and the ticks that make the server the
//! process that owns the DuckDB files.

use std::time::Duration;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::{ApplicationBuilder, Host, ServiceProvider};

use crate::manager::{Manager, manager};
use crate::{DuckDbConfig, Error, Migrations, Result, commands};

/// Adds DuckDB to an application.
pub trait RegistersDuckDb {
    /// Reads [`DuckDbConfig`] from the environment and makes the server the process that owns
    /// the DuckDB files: it opens them as soon as it starts, and checkpoints and closes them
    /// when it stops. `configure` registers the application's [migrations](crate::migrations!)
    /// on the [`DuckDb`] builder; they run as the default connection opens.
    ///
    /// It also adds the `duckdb:migrate`, `duckdb:migrate:status`, `duckdb:migrate:fresh` and
    /// `make:duckdb-migration` commands.
    ///
    /// ```ignore
    /// use laravel::Application;
    /// use laravel_duckdb::RegistersDuckDb;
    ///
    /// laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb");
    ///
    /// Application::configure().duckdb(|duck| {
    ///     duck.migrations(duck_migrations());
    /// })
    /// ```
    ///
    /// Without migrations: `Application::configure().duckdb(|_| {})`.
    #[must_use]
    fn duckdb(self, configure: impl FnOnce(&mut DuckDb) + 'static) -> Self;
}

impl RegistersDuckDb for ApplicationBuilder {
    fn duckdb(self, configure: impl FnOnce(&mut DuckDb) + 'static) -> Self {
        self.with_providers(|providers| {
            providers.add(DuckDbServiceProvider);
        })
        .with_services(|app| configure(app.duckdb()))
    }
}

/// What the application and packages register for DuckDB: the [`Migrations`] of the default
/// connection.
#[derive(Debug, Default)]
pub struct DuckDb {
    migrations: Migrations,
}

impl DuckDb {
    /// Adds migrations, built with [`migrations!`](crate::migrations!). Every registered
    /// migration runs in name order, whoever registered it.
    pub fn migrations(&mut self, migrations: Migrations) -> &mut Self {
        self.migrations.add(migrations);

        self
    }
}

/// The [`DuckDb`] builder, for a package's service provider:
///
/// ```ignore
/// use laravel::container::Registrar;
/// use laravel::foundation::ServiceProvider;
/// use laravel_duckdb::DuckDbRegistrar;
///
/// laravel_duckdb::migrations!(fn migrations = "database/duckdb");
///
/// struct StatsServiceProvider;
///
/// impl ServiceProvider for StatsServiceProvider {
///     fn register(&self, app: &mut Registrar) {
///         app.duckdb().migrations(migrations());
///     }
/// }
/// ```
pub trait DuckDbRegistrar {
    /// The application's [`DuckDb`] builder.
    fn duckdb(&mut self) -> &mut DuckDb;
}

impl DuckDbRegistrar for Registrar {
    fn duckdb(&mut self) -> &mut DuckDb {
        self.builder()
    }
}

struct DuckDbServiceProvider;

/// How often the server tries again to open a file another process held when it started.
const OPEN_EVERY: Duration = Duration::from_secs(60);

/// How often the server logs again that another process still holds a file.
const LOCKED_LOG_EVERY: Duration = Duration::from_hours(1);

/// The close tick never comes due on its own: it runs once, as the server stops.
const NEVER: Duration = Duration::from_hours(10 * 365 * 24);

impl ServiceProvider for DuckDbServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(DuckDbConfig::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        // The builder exists even when nothing registers migrations.
        app.duckdb();
        let config = app.config().section::<DuckDbConfig>().clone();
        let base_path = app.config().app.base_path.clone();
        let shutdown_timeout = *app.config().server.shutdown_timeout;
        app.singleton(move |app| {
            let config = config.clone();
            let base_path = base_path.clone();
            async move {
                let migrations = app.resolve::<DuckDb>().await?.migrations.clone();
                Ok(Manager::new(config, base_path, shutdown_timeout, migrations))
            }
        });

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
        commands::register(app.commands());
    }

    /// Refuses to start with two migrations of the same name.
    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let duplicates = app.resolve::<DuckDb>().await?.migrations.duplicates();
        if duplicates.is_empty() {
            return Ok(());
        }

        Err(Error::DuplicateMigrations(duplicates.into_iter().map(str::to_owned).collect()).into())
    }
}

/// Opens every connection, so the server holds its files from the start and the default one
/// runs its pending migrations. A file another process holds is logged the first time and then
/// once an hour, not on every try.
async fn open() -> Result<()> {
    let manager = manager().await?;
    for name in manager.connections() {
        match manager.database(name).await {
            Ok(_) if manager.opened_after_lock(name) => {
                tracing::info!(connection = name, "DuckDB opened the file that another process held");
            }
            Ok(_) => {}
            Err(error @ Error::Locked { .. }) => {
                if manager.should_log_locked(name, LOCKED_LOG_EVERY) {
                    tracing::warn!(
                        connection = name,
                        "{error}; the server tries again every {OPEN_EVERY:?}, and logs this again in \
                         {LOCKED_LOG_EVERY:?} if it still can't open it"
                    );
                }
            }
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

/// Writes the appended rows, checkpoints and closes every open connection of the application.
/// Queries after it fail with [`Error::Closed`].
///
/// The server does this by itself as it stops. A console command that wrote to DuckDB calls it
/// before it ends, so the next process to open the file doesn't replay the write-ahead log.
///
/// Each connection gets at most the server's `shutdown_timeout` (`SERVER_SHUTDOWN_TIMEOUT`).
/// When that runs out, the writes still queued are dropped and logged, and the write-ahead log
/// keeps everything written before.
///
/// # Errors
///
/// Returns the first error of a checkpoint or close; [`Error::Timeout`] when a connection
/// didn't close in time; an error for appended rows that were lost.
pub async fn close() -> Result<()> {
    manager().await?.close().await
}

/// Whether this process owns the default connection's file: it opens the connection when it
/// isn't open yet, running its pending migrations, and answers `false` when another process
/// holds the file.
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
