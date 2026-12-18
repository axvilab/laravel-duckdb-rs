//! The application's DuckDB connections: each opens on first use and stays open until the
//! application stops.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use laravel::container::Inject;
use tokio::sync::OnceCell;

use crate::config::Storage;
use crate::database::{Database, Lane};
use crate::job::lock;
use crate::migrations::{Migrations, Ran, drop_all, migrate, ran};
use crate::{DuckDbConfig, Error, Result};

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
    /// The migrations of the default connection, which run as it opens.
    migrations: Migrations,
    databases: Mutex<BTreeMap<String, Arc<OnceCell<Arc<Database>>>>>,
    closed: AtomicBool,
    /// When the server last logged that another process holds a connection's file, by name.
    locked_logged: Mutex<BTreeMap<String, Instant>>,
}

/// The application's manager.
pub(crate) async fn manager() -> Result<Inject<Manager>> {
    laravel::resolve::<Manager>()
        .await
        .map_err(|_| Error::Query("DuckDB isn't set up: call `.duckdb(..)` on the application's builder".to_owned()))
}

impl Manager {
    pub(crate) fn new(
        config: DuckDbConfig,
        base_path: PathBuf,
        shutdown_timeout: Duration,
        migrations: Migrations,
    ) -> Self {
        Self {
            config,
            base_path,
            shutdown_timeout,
            migrations,
            databases: Mutex::new(BTreeMap::new()),
            closed: AtomicBool::new(false),
            locked_logged: Mutex::new(BTreeMap::new()),
        }
    }

    pub(crate) fn default_connection(&self) -> &str {
        &self.config.default
    }

    /// The names of every configured connection.
    pub(crate) fn connections(&self) -> impl Iterator<Item = &str> {
        self.config.connections.keys().map(String::as_str)
    }

    /// The open database of the connection `name`, opened now if it isn't yet. The default
    /// connection runs its pending migrations as it opens, before any query reaches it. An open
    /// that fails, or whose migration fails, runs again on the next call.
    pub(crate) async fn database(&self, name: &str) -> Result<Arc<Database>> {
        self.database_with(name, async |database| self.migrate_on_open(name, database).await)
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

    /// Runs the pending migrations on the default connection that just opened.
    async fn migrate_on_open(&self, name: &str, database: &Arc<Database>) -> Result<()> {
        if name != self.default_connection() || self.migrations.is_empty() {
            return Ok(());
        }
        migrate(database, name, &self.migrations, |migration| {
            tracing::info!(migration, "running the DuckDB migration");
        })
        .await?;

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
                Ok(())
            })
            .await?;
        if let Some(ran) = ran {
            return Ok(ran);
        }

        migrate(&database, name, &self.migrations, starting).await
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
                Ok(())
            })
            .await?;
        if let Some(ran) = ran {
            return Ok(ran);
        }

        drop_all(&database).await?;
        migrate(&database, name, &self.migrations, starting).await
    }

    /// The migrations recorded on the default connection. When it isn't open, it opens just to
    /// read them, without migrating, and closes again.
    pub(crate) async fn ran(&self) -> Result<Vec<Ran>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
        let name = self.default_connection();
        if let Some(database) = self.cell(name).get() {
            return database.run(Lane::Writer, ran).await;
        }

        let database = self.open(name).await?;
        let recorded = database.run(Lane::Writer, ran).await;
        self.close_database(database).await;

        recorded
    }

    /// The migrations the application registered.
    pub(crate) const fn migrations(&self) -> &Migrations {
        &self.migrations
    }

    /// Opens the database of the connection `name`.
    async fn open(&self, name: &str) -> Result<Arc<Database>> {
        let config = self
            .config
            .connections
            .get(name)
            .ok_or_else(|| Error::UnknownConnection(name.to_owned()))?
            .clone();
        let path = match &config.storage {
            Storage::File(path) => Some(std::path::absolute(self.base_path.join(path)).map_err(|error| {
                Error::Query(format!("the DuckDB path {} can't be resolved: {error}", path.display()))
            })?),
            Storage::Memory => None,
        };

        tokio::task::spawn_blocking(move || Database::open(&config, path.as_deref()))
            .await
            .map_err(|error| Error::Query(format!("opening DuckDB failed: {error}")))?
            .map(Arc::new)
    }

    /// Closes a database that isn't in its cell; a failure is logged.
    async fn close_database(&self, database: Arc<Database>) {
        let timeout = self.shutdown_timeout;
        match tokio::task::spawn_blocking(move || database.close(timeout)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!("closing DuckDB failed: {error}"),
            Err(error) => tracing::warn!("closing DuckDB failed: {error}"),
        }
    }

    fn cell(&self, name: &str) -> Arc<OnceCell<Arc<Database>>> {
        let mut databases = lock(&self.databases);

        Arc::clone(databases.entry(name.to_owned()).or_default())
    }

    /// Whether to log, now, that another process holds the file of the connection `name`: the
    /// first time, and then once every `every` while it does.
    pub(crate) fn should_log_locked(&self, name: &str, every: Duration) -> bool {
        let mut logged = lock(&self.locked_logged);
        if logged.get(name).is_some_and(|at| at.elapsed() < every) {
            return false;
        }
        logged.insert(name.to_owned(), Instant::now());

        true
    }

    /// Forgets that another process held the file of the connection `name`; `true` when it did.
    pub(crate) fn opened_after_lock(&self, name: &str) -> bool {
        lock(&self.locked_logged).remove(name).is_some()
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

/// The database the current task sets up for the connection `name`, if it does.
fn opening(name: &str) -> Option<Arc<Database>> {
    OPENING
        .try_with(|(opening, database)| (opening == name).then(|| Arc::clone(database)))
        .ok()
        .flatten()
}
