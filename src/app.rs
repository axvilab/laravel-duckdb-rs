//! Registration: `Application::configure().duckdb(..)`, the [`DuckDb`] builder that the
//! application and packages register migrations on, and the ticks that make the server the
//! process that owns the DuckDB files.

use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;
use laravel::config::app::Environment;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::{ApplicationBuilder, Host, ServiceProvider};

use crate::database::Lane;
use crate::function::{Function, ScalarFunction};
use crate::maintenance::{Retention, exact, retain};
use crate::manager::{Manager, manager};
use crate::search::SearchIndex;
use crate::trace::Listeners;
use crate::{DuckDbConfig, Error, Migrations, Result, commands};

/// Adds DuckDB to an application.
pub trait RegistersDuckDb {
    /// Reads [`DuckDbConfig`] from the environment and makes the server the process that owns
    /// the DuckDB files: it opens them as soon as it starts, and checkpoints and closes them
    /// when it stops. `configure` registers the application's [migrations](crate::migrations!)
    /// on the [`DuckDb`] builder; they run as the default connection opens.
    ///
    /// It also adds the `duckdb:migrate`, `duckdb:migrate:status`, `duckdb:migrate:fresh`,
    /// `make:duckdb-migration`, `duckdb:status`, `duckdb:summarize`, `duckdb:compact`,
    /// `duckdb:extensions:install` and `duckdb:search:rebuild` commands, and `duckdb:archive`
    /// with a database feature.
    ///
    /// Calling it again adds what the second `configure` registers to the first.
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

    /// Gives each test application a DuckDB database of its own, in memory, with the migrations
    /// run, in the shape of Laravel Rust's `refresh_database`:
    ///
    /// ```ignore
    /// use laravel::foundation::ApplicationBuilder;
    /// use laravel_duckdb::RegistersDuckDb;
    ///
    /// pub fn configure() -> ApplicationBuilder {
    ///     crate::app::configure()
    ///         .for_testing(env!("CARGO_MANIFEST_DIR"))
    ///         .refresh_duckdb()
    /// }
    /// ```
    ///
    /// The default connection lives in memory, whatever `DUCKDB_PATH` says, and opens as the
    /// application boots, running every migration; it's gone when the application drops. Tests
    /// running at the same time never share it. Other connections stay as they're configured.
    ///
    /// It adds DuckDB to the application as [`duckdb`](Self::duckdb) does, so it works with or
    /// without that call. The application fails to boot unless `APP_ENV` is `testing`, as test
    /// applications are, and when a migration fails.
    #[must_use]
    fn refresh_duckdb(self) -> Self;
}

impl RegistersDuckDb for ApplicationBuilder {
    fn duckdb(self, configure: impl FnOnce(&mut DuckDb) + 'static) -> Self {
        self.with_providers(|providers| {
            providers.add(DuckDbServiceProvider);
        })
        .with_services(|app| configure(app.duckdb()))
    }

    fn refresh_duckdb(self) -> Self {
        self.duckdb(|duck| duck.refresh = true)
    }
}

/// What the application and packages register for DuckDB: the default connection's
/// [`Migrations`], [`Retention`] rules, compaction and [`SearchIndex`]es, and the Rust functions
/// SQL calls on every connection.
#[derive(Debug, Default)]
pub struct DuckDb {
    pub(crate) migrations: Migrations,
    pub(crate) retention: Vec<Retention>,
    pub(crate) compaction: Option<Duration>,
    pub(crate) functions: Vec<Function>,
    pub(crate) search_indexes: Vec<SearchIndex>,
    /// Whether each test gets a database of its own in memory: `refresh_duckdb`.
    pub(crate) refresh: bool,
    /// Whether the service provider registered itself already, when `.duckdb(..)` runs twice.
    registered: bool,
}

impl DuckDb {
    /// Adds migrations, built with [`migrations!`](crate::migrations!). Every registered
    /// migration runs in name order, whoever registered it.
    pub fn migrations(&mut self, migrations: Migrations) -> &mut Self {
        self.migrations.add(migrations);

        self
    }

    /// Adds a rule that deletes a table's old rows in the server:
    /// `duck.retention(Retention::table("events").keep(7.days()))`.
    pub fn retention(&mut self, rule: Retention) -> &mut Self {
        self.retention.push(rule);

        self
    }

    /// Compacts the default connection's file in the server every `interval`, such as
    /// `1.day()` with `laravel::time::ToSpan`, or a `Duration`: copies it into a new
    /// file without the space deleted rows left, as `duckdb:compact` does.
    ///
    /// The interval counts from when the file was made, which a compaction does, so restarts
    /// don't put it off. While it copies, writes wait and running queries are cancelled.
    pub fn compaction(&mut self, interval: impl Into<ZonedDateTimeArithmetic>) -> &mut Self {
        self.compaction = Some(exact(interval));

        self
    }

    /// Adds a full-text index on a table of the default connection, for [`search`](crate::search):
    ///
    /// ```ignore
    /// duck.search_index(SearchIndex::table("posts").columns(["title", "body"]).stemmer(Stemmer::English));
    /// ```
    ///
    /// The connection loads the `fts` [`Extension`](crate::Extension), or it doesn't open, with
    /// [`Error::ExtensionNotEnabled`]. The index is built as the database opens, after the
    /// migrations, unless it's there already as registered; see [`SearchIndex`]. A second index
    /// on the same table replaces the first.
    pub fn search_index(&mut self, index: SearchIndex) -> &mut Self {
        self.search_indexes
            .retain(|registered| registered.table_name() != index.table_name());
        self.search_indexes.push(index);

        self
    }

    /// Lets SQL call `function` as `name`, on every connection, the readers' and the writer's:
    ///
    /// ```ignore
    /// duck.function("slugify", |title: &str| title.to_lowercase().replace(' ', "-"));
    /// ```
    ///
    /// and then `SELECT slugify(title) FROM posts`. It takes up to four arguments of the
    /// [`FunctionArg`](crate::FunctionArg) types and returns a
    /// [`FunctionOutput`](crate::FunctionOutput): an `Option` returns NULL, and a `Result`'s error
    /// fails the query with its message. A row whose argument is NULL is NULL without a call, and
    /// a panic fails the query too.
    ///
    /// DuckDB may call it once for the same arguments, such as for a constant; one that returns
    /// something else each time, such as a random value, registers with
    /// [`volatile_function`](Self::volatile_function).
    ///
    /// The name is letters, digits and underscores, not starting with a digit, and registered
    /// once: otherwise the database doesn't open.
    pub fn function<Args: 'static>(&mut self, name: &str, function: impl ScalarFunction<Args>) -> &mut Self {
        self.functions.push(Function::new::<_, Args, false>(name, function));

        self
    }

    /// Lets SQL call `function` as `name`, as [`function`](Self::function) does, and calls it for
    /// every row, never once for the same arguments: for a function that returns something
    /// else each time, such as a random value or the time.
    pub fn volatile_function<Args: 'static>(&mut self, name: &str, function: impl ScalarFunction<Args>) -> &mut Self {
        self.functions.push(Function::new::<_, Args, true>(name, function));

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

/// How often the server logs again that a file still doesn't open for the same reason.
const FAILURE_LOG_EVERY: Duration = Duration::from_hours(1);

/// How often the server looks for retention rules and a compaction that are due.
const MAINTAIN_EVERY: Duration = Duration::from_mins(1);

/// The close tick never comes due on its own: it runs once, as the server stops.
const NEVER: Duration = Duration::from_hours(10 * 365 * 24);

impl ServiceProvider for DuckDbServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(DuckDbConfig::from_env(env));
        config.set(Listeners::default());
    }

    fn register(&self, app: &mut Registrar) {
        // `.duckdb(..)` called twice adds the provider twice; the second does nothing.
        if std::mem::replace(&mut app.duckdb().registered, true) {
            return;
        }
        let config = app.config().section::<DuckDbConfig>().clone();
        let base_path = app.config().app.base_path.clone();
        let shutdown_timeout = *app.config().server.shutdown_timeout;
        let listeners = app.config().section::<Listeners>().clone();
        app.singleton(move |app| {
            let config = config.clone();
            let base_path = base_path.clone();
            let listeners = listeners.clone();
            async move {
                let duck = app.resolve::<DuckDb>().await?;
                Ok(Manager::new(config, base_path, shutdown_timeout, listeners, &duck))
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
        app.ticks()
            .every(MAINTAIN_EVERY, async || Ok(apply_retention().await?))
            .name("duckdb-retention")
            .when(Host::is_server);
        app.ticks()
            .every(MAINTAIN_EVERY, async || Ok(compact_when_due().await?))
            .name("duckdb-compaction")
            .when(Host::is_server);
        app.ticks()
            .every(MAINTAIN_EVERY, async || Ok(rebuild_search_indexes_when_due().await?))
            .name("duckdb-search")
            .when(Host::is_server);
        commands::register(app.commands());
    }

    /// Refuses to start with two migrations of the same name. With `refresh_duckdb`, opens the
    /// test's database in memory, which runs the migrations.
    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let duck = app.resolve::<DuckDb>().await?;
        let duplicates = duck.migrations.duplicates();
        if !duplicates.is_empty() {
            return Err(Error::DuplicateMigrations(duplicates.into_iter().map(str::to_owned).collect()).into());
        }
        if !duck.refresh {
            return Ok(());
        }
        let environment = &app.config().app.env;
        if *environment != Environment::Testing {
            return Err(laravel::Error::msg(format!(
                "`refresh_duckdb` replaces the DuckDB database, so it only runs when `APP_ENV` is `testing`, not \
                 `{environment}`"
            )));
        }
        let manager = app.resolve::<Manager>().await?;
        manager.database(manager.default_connection()).await?;

        Ok(())
    }
}

/// Opens every connection, so the server holds its files from the start and the default one
/// runs its pending migrations. A connection that doesn't open, because another process holds
/// its file or a migration fails, is logged the first time and then once an hour while the
/// error stays the same, not on every try.
async fn open() -> Result<()> {
    let manager = manager().await?;
    for name in manager.connections() {
        match manager.database(name).await {
            Ok(_) if manager.recovered(name) => {
                tracing::info!(
                    connection = name,
                    "DuckDB opened the connection that failed to open before"
                );
            }
            Ok(_) => {}
            Err(error) => log_failure(&manager, name, &error),
        }
    }

    Ok(())
}

/// Logs that the connection `name` didn't open, unless it was logged lately with the same error.
fn log_failure(manager: &Manager, name: &str, error: &Error) {
    if !manager.should_log_failure(name, error, FAILURE_LOG_EVERY) {
        return;
    }
    let again = format!(
        "the server tries again every {OPEN_EVERY:?}, and logs this again in {FAILURE_LOG_EVERY:?} if it still \
         fails the same way"
    );
    if matches!(error, Error::Locked { .. }) {
        tracing::warn!(connection = name, "{error}; {again}");
    } else {
        tracing::error!(connection = name, "{error}; {again}");
    }
}

/// Runs the retention rules that are due on the default connection, when the server holds it.
/// While it doesn't, no rule counts as run, so each runs as soon as the file opens.
async fn apply_retention() -> Result<()> {
    let manager = manager().await?;
    if !manager.has_retention() {
        return Ok(());
    }
    // A connection that doesn't open is the open tick's to log.
    let Ok(database) = manager.database(manager.default_connection()).await else {
        return Ok(());
    };
    let rules = manager.due_retention();
    if rules.is_empty() {
        return Ok(());
    }

    let now = laravel::now().timestamp();
    let outcomes = database
        .run(Lane::Writer, move |connection| retain(connection, &rules, now))
        .await?;
    for (table, outcome) in outcomes {
        match outcome {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(
                table,
                deleted,
                "DuckDB retention deleted {deleted} old rows from `{table}`"
            ),
            Err(error) => tracing::error!(table, "DuckDB retention of `{table}` failed: {error}"),
        }
    }

    Ok(())
}

/// Compacts the default connection's file when `compaction` is set and it's due, and the
/// server holds it.
async fn compact_when_due() -> Result<()> {
    let manager = manager().await?;
    if !manager.compaction_due()? || manager.database(manager.default_connection()).await.is_err() {
        return Ok(());
    }

    let compacted = manager.compact(manager.default_connection()).await?;
    tracing::info!(
        before = compacted.before,
        after = compacted.after,
        "DuckDB compacted its file from {} to {} bytes",
        compacted.before,
        compacted.after
    );

    Ok(())
}

/// Rebuilds the search indexes whose `rebuild_every` is due, when the server holds the default
/// connection. A rebuild that fails is logged, and the index stays as it was until the next.
async fn rebuild_search_indexes_when_due() -> Result<()> {
    let manager = manager().await?;
    let due = manager.due_search_rebuilds();
    if due.is_empty() {
        return Ok(());
    }
    // A connection that doesn't open is the open tick's to log.
    if manager.database(manager.default_connection()).await.is_err() {
        return Ok(());
    }

    for table in due {
        match manager.rebuild_search_index(&table).await {
            Ok(()) => tracing::info!(table, "DuckDB rebuilt the search index of `{table}`"),
            Err(error) => tracing::error!(table, "{error}"),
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
