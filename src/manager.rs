//! The application's DuckDB connections: each opens on first use and stays open until the
//! application stops.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use laravel::container::Inject;
use tokio::sync::{OnceCell, RwLock};

use crate::app::DuckDb;
use crate::config::{ConnectionConfig, Storage};
use crate::database::{Database, Lane, Opening, Preparation, blocking};
use crate::function::Function;
use crate::job::lock;
use crate::maintenance::{self, Compacted, Retention};
use crate::migrations::{Migrations, Ran, drop_all, migrate, ran};
use crate::search::SearchIndex;
use crate::trace::Listeners;
use crate::transaction::joined;
use crate::{AccessMode, DuckDbConfig, Error, Extension, Result};

tokio::task_local! {
    /// The connection whose database the current task sets up as it opens, such as by running
    /// its migrations: their queries reach it before anything else can.
    static OPENING: (String, Arc<Database>);
}

/// The open databases of one application, by connection name.
pub(crate) struct Manager {
    config: DuckDbConfig,
    base_path: PathBuf,
    /// The longest a close may take: the server's `shutdown_timeout`.
    shutdown_timeout: Duration,
    /// The application's query listeners.
    listeners: Listeners,
    /// The migrations of the default connection, which run as it opens.
    migrations: Migrations,
    /// The Rust functions SQL calls, registered on every database as it opens.
    functions: Vec<Function>,
    /// The retention rules of the default connection, each with when it last ran.
    retention: Mutex<Vec<(Retention, Option<Instant>)>>,
    /// How often the server compacts the default connection's file.
    compaction: Option<Duration>,
    /// The search indexes of the default connection, each with when it was last rebuilt, or
    /// when the manager was made.
    search_indexes: Mutex<Vec<(SearchIndex, Instant)>>,
    /// When the manager was made: the last compaction, when the file system can't tell.
    started: SystemTime,
    databases: Mutex<BTreeMap<String, Arc<OnceCell<Arc<Database>>>>>,
    closed: AtomicBool,
    /// Held to reach or open a database; a compaction holds it alone while it swaps the file.
    swap: RwLock<()>,
    /// The last failure the server logged for a connection that didn't open, by name.
    failures: Mutex<BTreeMap<String, Failure>>,
}

/// A failure to open that the server logged.
struct Failure {
    message: String,
    at: Instant,
}

/// The application's manager.
pub(crate) async fn manager() -> Result<Inject<Manager>> {
    laravel::resolve::<Manager>()
        .await
        .map_err(|_| Error::Query("DuckDB isn't set up: call `.duckdb(..)` on the application's builder".to_owned()))
}

impl Manager {
    /// The manager of the connections in `config`, with what the application registered on
    /// `duck`. When `duck` refreshes DuckDB for tests, the default connection lives in memory.
    pub(crate) fn new(
        mut config: DuckDbConfig,
        base_path: PathBuf,
        shutdown_timeout: Duration,
        listeners: Listeners,
        duck: &DuckDb,
    ) -> Self {
        if duck.refresh
            && let Some(connection) = config.connections.get_mut(&config.default)
        {
            connection.storage = Storage::Memory;
        }

        Self {
            config,
            base_path,
            shutdown_timeout,
            listeners,
            migrations: duck.migrations.clone(),
            functions: duck.functions.clone(),
            retention: Mutex::new(duck.retention.iter().map(|rule| (rule.clone(), None)).collect()),
            compaction: duck.compaction,
            search_indexes: Mutex::new(
                duck.search_indexes
                    .iter()
                    .map(|index| (index.clone(), Instant::now()))
                    .collect(),
            ),
            started: SystemTime::now(),
            databases: Mutex::new(BTreeMap::new()),
            closed: AtomicBool::new(false),
            swap: RwLock::new(()),
            failures: Mutex::new(BTreeMap::new()),
        }
    }

    pub(crate) fn default_connection(&self) -> &str {
        &self.config.default
    }

    /// The names of every configured connection.
    pub(crate) fn connections(&self) -> impl Iterator<Item = &str> {
        self.config.connections.keys().map(String::as_str)
    }

    /// The settings of the connection `name`.
    pub(crate) fn connection_config(&self, name: &str) -> Result<&ConnectionConfig> {
        self.config
            .connections
            .get(name)
            .ok_or_else(|| Error::UnknownConnection(name.to_owned()))
    }

    /// The application's root.
    pub(crate) fn base_path(&self) -> &std::path::Path {
        &self.base_path
    }

    /// The application's DuckDB config.
    pub(crate) const fn config(&self) -> &DuckDbConfig {
        &self.config
    }

    /// Where DuckDB finds its extensions, when the config says.
    pub(crate) fn extension_directory(&self) -> Option<PathBuf> {
        self.config
            .extension_directory
            .as_ref()
            .map(|directory| self.base_path.join(directory))
    }

    /// The absolute path of the connection `name`'s file, or `None` for a database in memory.
    pub(crate) fn file(&self, name: &str) -> Result<Option<PathBuf>> {
        let Storage::File(path) = &self.connection_config(name)?.storage else {
            return Ok(None);
        };

        std::path::absolute(self.base_path.join(path))
            .map(Some)
            .map_err(|error| Error::Query(format!("the DuckDB path {} can't be resolved: {error}", path.display())))
    }

    /// The open database of the connection `name`, opened now if it isn't yet. The default
    /// connection runs its pending migrations as it opens, before any query reaches it. An open
    /// that fails, or whose migration fails, runs again on the next call.
    pub(crate) async fn database(&self, name: &str) -> Result<Arc<Database>> {
        self.database_with(name, async |database| self.set_up(name, database).await)
            .await
    }

    /// The open database of the connection `name`. When this call opens it, `on_open` runs on
    /// it first, instead of the migrations, and nothing else can use it until `on_open` returns;
    /// when `on_open` fails, the database closes again and the error is returned.
    async fn database_with(
        &self,
        name: &str,
        on_open: impl AsyncFnOnce(&Arc<Database>) -> Result<()>,
    ) -> Result<Arc<Database>> {
        if let Some(database) = opening(name) {
            return Ok(database);
        }
        let _reaching = self.swap.read().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
        let cell = self.cell(name);

        let database = cell
            .get_or_try_init(|| async {
                let database = self.open(name).await?;
                let set_up = OPENING
                    .scope((name.to_owned(), Arc::clone(&database)), on_open(&database))
                    .await;
                if let Err(error) = set_up {
                    self.close_database(database).await;
                    return Err(error);
                }
                Ok(database)
            })
            .await?;

        Ok(Arc::clone(database))
    }

    /// Sets up a database that just opened: runs the default connection's pending migrations,
    /// then builds its search indexes that aren't there as registered.
    async fn set_up(&self, name: &str, database: &Arc<Database>) -> Result<()> {
        if name != self.default_connection() {
            return Ok(());
        }
        if !self.migrations.is_empty() {
            migrate(database, name, &self.migrations, |migration| {
                tracing::info!(migration, "running the DuckDB migration");
            })
            .await?;
        }

        self.ensure_search_indexes(database).await
    }

    /// Builds each search index of the default connection that's missing, defined otherwise or
    /// without its triggers, on the writer. The connection must load `fts`.
    async fn ensure_search_indexes(&self, database: &Arc<Database>) -> Result<()> {
        let indexes: Vec<SearchIndex> = lock(&self.search_indexes)
            .iter()
            .map(|(index, _)| index.clone())
            .collect();
        if indexes.is_empty() {
            return Ok(());
        }
        let config = self.connection_config(self.default_connection())?;
        if !config.extensions.contains(&Extension::Fts) {
            return Err(Error::ExtensionNotEnabled(Extension::Fts));
        }

        database
            .run(Lane::Writer, move |connection| {
                for index in &indexes {
                    if index.ensure(connection)? {
                        let table = index.table_name();
                        tracing::info!(table, "DuckDB built the search index of `{table}`");
                    }
                }
                Ok(())
            })
            .await
    }

    /// The search index registered for `table`.
    pub(crate) fn search_index(&self, table: &str) -> Result<SearchIndex> {
        lock(&self.search_indexes)
            .iter()
            .find(|(index, _)| index.table_name() == table)
            .map(|(index, _)| index.clone())
            .ok_or_else(|| Error::UnknownSearchIndex(table.to_owned()))
    }

    /// The tables of every registered search index.
    pub(crate) fn search_tables(&self) -> Vec<String> {
        lock(&self.search_indexes)
            .iter()
            .map(|(index, _)| index.table_name().to_owned())
            .collect()
    }

    /// The tables whose search index is due for its `rebuild_every`.
    pub(crate) fn due_search_rebuilds(&self) -> Vec<String> {
        lock(&self.search_indexes)
            .iter()
            .filter(|(index, rebuilt)| index.rebuild_interval().is_some_and(|every| rebuilt.elapsed() >= every))
            .map(|(index, _)| index.table_name().to_owned())
            .collect()
    }

    /// Builds the search index of `table` again, on the writer of the default connection.
    pub(crate) async fn rebuild_search_index(&self, table: &str) -> Result<()> {
        let index = self.search_index(table)?;
        let database = self.database(self.default_connection()).await?;
        if joined(&database).is_some() {
            return Err(Error::Query(
                "a search index can't be rebuilt inside a transaction on the same connection: the transaction holds \
                 the writer until it ends"
                    .to_owned(),
            ));
        }
        database
            .run(Lane::Writer, move |connection| index.build(connection))
            .await?;
        if let Some((_, rebuilt)) = lock(&self.search_indexes)
            .iter_mut()
            .find(|(index, _)| index.table_name() == table)
        {
            *rebuilt = Instant::now();
        }

        Ok(())
    }

    /// Runs the pending migrations of the default connection, opening it if it isn't open, and
    /// returns how many ran. `starting` gets each one's name before it runs.
    pub(crate) async fn migrate(&self, mut starting: impl FnMut(&str) + Send) -> Result<usize> {
        let name = self.default_connection();
        let mut ran = None;
        let database = self
            .database_with(name, async |database| {
                ran = Some(migrate(database, name, &self.migrations, &mut starting).await?);
                self.ensure_search_indexes(database).await
            })
            .await?;
        if let Some(ran) = ran {
            return Ok(ran);
        }

        let ran = migrate(&database, name, &self.migrations, starting).await?;
        self.ensure_search_indexes(&database).await?;

        Ok(ran)
    }

    /// Drops everything in the default connection's database and runs every migration, as
    /// [`Self::migrate`] does.
    pub(crate) async fn fresh(&self, mut starting: impl FnMut(&str) + Send) -> Result<usize> {
        let name = self.default_connection();
        let mut ran = None;
        let database = self
            .database_with(name, async |database| {
                drop_all(database).await?;
                ran = Some(migrate(database, name, &self.migrations, &mut starting).await?);
                self.ensure_search_indexes(database).await
            })
            .await?;
        if let Some(ran) = ran {
            return Ok(ran);
        }

        drop_all(&database).await?;
        let ran = migrate(&database, name, &self.migrations, starting).await?;
        self.ensure_search_indexes(&database).await?;

        Ok(ran)
    }

    /// The migrations recorded on the default connection, as [`Self::inspect`] reads them.
    pub(crate) async fn ran(&self) -> Result<Vec<Ran>> {
        self.inspect(self.default_connection(), ran).await
    }

    /// Runs `work` on the writer of the connection `name`. When the connection isn't open, it
    /// opens just for `work`, without migrating, and closes again, so looking changes nothing.
    pub(crate) async fn inspect<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let _reaching = self.swap.read().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
        if let Some(database) = self.cell(name).get() {
            return database.run(Lane::Writer, work).await;
        }

        let database = self.open(name).await?;
        let result = database.run(Lane::Writer, work).await;
        self.close_database(database).await;

        result
    }

    /// The appended rows waiting for the writer of the connection `name`, when it's open in
    /// this process.
    pub(crate) fn queued_rows(&self, name: &str) -> Option<usize> {
        self.cell(name).get()?.queued_rows().ok()
    }

    /// The migrations the application registered.
    pub(crate) const fn migrations(&self) -> &Migrations {
        &self.migrations
    }

    /// Opens the database of the connection `name`, with the application's database attached
    /// when the connection says so.
    async fn open(&self, name: &str) -> Result<Arc<Database>> {
        let config = self.connection_config(name)?.clone();
        let opening = Opening {
            name: name.to_owned(),
            path: self.file(name)?,
            extensions: self.extension_directory(),
            allowed_directories: self.allowed_directories()?,
            listeners: self.listeners.clone(),
            functions: self.functions.clone(),
            prepare: open_preparation(&config)?,
            config,
        };

        blocking(move || Database::open(opening)).await.map(Arc::new)
    }

    /// The absolute directories DuckDB may reach files in.
    fn allowed_directories(&self) -> Result<Vec<PathBuf>> {
        self.config
            .allowed_directories
            .iter()
            .map(|directory| {
                std::path::absolute(self.base_path.join(directory)).map_err(|error| {
                    Error::Query(format!(
                        "the directory {} can't be resolved: {error}",
                        directory.display()
                    ))
                })
            })
            .collect()
    }

    /// Closes a database that isn't in its cell; a failure is logged.
    async fn close_database(&self, database: Arc<Database>) {
        if let Err(error) = self.close_now(database).await {
            tracing::warn!("closing DuckDB failed: {error}");
        }
    }

    /// Writes a database's appended rows, checkpoints it and closes it, within the server's
    /// shutdown timeout.
    async fn close_now(&self, database: Arc<Database>) -> Result<()> {
        let timeout = self.shutdown_timeout;

        blocking(move || database.close(timeout)).await
    }

    fn cell(&self, name: &str) -> Arc<OnceCell<Arc<Database>>> {
        let mut databases = lock(&self.databases);

        Arc::clone(databases.entry(name.to_owned()).or_default())
    }

    /// Whether to log, now, that the connection `name` failed to open with `error`: the first
    /// time, when the error changes, and then once every `every` while it stays the same.
    pub(crate) fn should_log_failure(&self, name: &str, error: &Error, every: Duration) -> bool {
        let message = error.to_string();
        let mut failures = lock(&self.failures);
        let repeated = failures
            .get(name)
            .is_some_and(|last| last.message == message && last.at.elapsed() < every);
        if repeated {
            return false;
        }
        failures.insert(
            name.to_owned(),
            Failure {
                message,
                at: Instant::now(),
            },
        );

        true
    }

    /// Forgets that the connection `name` failed to open; `true` when it had.
    pub(crate) fn recovered(&self, name: &str) -> bool {
        lock(&self.failures).remove(name).is_some()
    }

    /// Whether the application registered retention rules.
    pub(crate) fn has_retention(&self) -> bool {
        !lock(&self.retention).is_empty()
    }

    /// The retention rules due now, marked as run.
    pub(crate) fn due_retention(&self) -> Vec<Retention> {
        let mut rules = lock(&self.retention);

        rules
            .iter_mut()
            .filter(|(rule, ran)| ran.is_none_or(|ran| ran.elapsed() >= rule.interval()))
            .map(|(rule, ran)| {
                *ran = Some(Instant::now());
                rule.clone()
            })
            .collect()
    }

    /// Whether the default connection's file is due for compaction: `compaction` is set and its
    /// interval has passed since the file was made, or since the server started when the file
    /// system doesn't record that.
    pub(crate) fn compaction_due(&self) -> Result<bool> {
        let Some(every) = self.compaction else {
            return Ok(false);
        };
        let Some(path) = self.file(self.default_connection())? else {
            return Ok(false);
        };
        let made = maintenance::made_at(&path).unwrap_or(self.started);

        Ok(made.elapsed().is_ok_and(|age| age >= every))
    }

    /// Compacts the file of the connection `name`: copies it into a new file without the space
    /// deleted rows left, and puts that in its place.
    ///
    /// It opens the connection first, so another process's lock stops it with
    /// [`Error::Locked`]. Then it holds every query back, closes the database, copies and swaps
    /// the file, and opens it again. Queries that were running are cancelled.
    pub(crate) async fn compact(&self, name: &str) -> Result<Compacted> {
        let config = self.connection_config(name)?.clone();
        let Some(path) = self.file(name)? else {
            return Err(Error::Query(
                "a DuckDB database in memory can't be compacted".to_owned(),
            ));
        };
        if config.access_mode == AccessMode::ReadOnly {
            return Err(Error::Query(
                "a read-only DuckDB connection can't be compacted".to_owned(),
            ));
        }
        self.database(name).await?;

        let compacted = {
            let _alone = self.swap.write().await;
            if self.closed.load(Ordering::SeqCst) {
                return Err(Error::Closed);
            }
            let cell = lock(&self.databases).remove(name);
            if let Some(database) = cell.and_then(|cell| cell.get().cloned()) {
                self.close_now(database).await?;
            }
            let extensions = self.extension_directory();
            let prepare = copy_preparation(&config)?;
            blocking(move || maintenance::compact(&path, extensions.as_deref(), prepare)).await
        };
        // The server takes the file back at once, before another process can.
        self.database(name).await?;

        compacted
    }

    /// Closes every open database: writes its appended rows, checkpoints it and lets go of its
    /// file, each within the server's shutdown timeout. Later queries fail with
    /// [`Error::Closed`].
    pub(crate) async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::SeqCst);
        let cells: Vec<_> = lock(&self.databases).values().cloned().collect();
        let mut result = Ok(());
        let timeout = self.shutdown_timeout;
        for database in cells.iter().filter_map(|cell| cell.get().cloned()) {
            let closed = tokio::task::spawn_blocking(move || database.close(timeout))
                .await
                .map_err(|error| Error::Query(format!("closing DuckDB failed: {error}")))
                .and_then(|closed| closed);
            result = result.and(closed);
        }

        result
    }
}

/// Attaches the application's database to a database that just opened, when its connection
/// attaches it, with the extension it loaded.
#[cfg(feature = "app-database")]
fn open_preparation(config: &ConnectionConfig) -> Result<Preparation> {
    if !config.attach_app_database {
        return Ok(Box::new(|_| Ok(())));
    }
    let app = crate::attach::AppDatabase::from_config()?;
    let extensions = config.extensions.clone();

    Ok(Box::new(move |connection| {
        crate::attach::attach(connection, &app, &extensions, AccessMode::ReadOnly)
    }))
}

#[cfg(not(feature = "app-database"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the same shape as with the `app-database` feature"
)]
fn open_preparation(_: &ConnectionConfig) -> Result<Preparation> {
    Ok(Box::new(|_| Ok(())))
}

/// Attaches the application's database to the database that copies the file, when the
/// connection attaches it, so views that read from it can be copied.
#[cfg(feature = "app-database")]
fn copy_preparation(config: &ConnectionConfig) -> Result<Preparation> {
    if !config.attach_app_database {
        return Ok(Box::new(|_| Ok(())));
    }
    let app = crate::attach::AppDatabase::from_config()?;

    Ok(Box::new(move |connection| {
        app.attach_standalone(connection, AccessMode::ReadOnly)
    }))
}

#[cfg(not(feature = "app-database"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the same shape as with the `app-database` feature"
)]
fn copy_preparation(_: &ConnectionConfig) -> Result<Preparation> {
    Ok(Box::new(|_| Ok(())))
}

/// The database the current task sets up for the connection `name`, if it does.
fn opening(name: &str) -> Option<Arc<Database>> {
    OPENING
        .try_with(|(opening, database)| (opening == name).then(|| Arc::clone(database)))
        .ok()
        .flatten()
}
