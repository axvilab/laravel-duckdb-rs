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
use crate::database::Database;
use crate::job::lock;
use crate::{DuckDbConfig, Error, Result};

/// The open databases of one application, by connection name.
pub(crate) struct Manager {
    config: DuckDbConfig,
    base_path: PathBuf,
    /// The longest a close may take: the server's `shutdown_timeout`.
    shutdown_timeout: Duration,
    databases: Mutex<BTreeMap<String, Arc<OnceCell<Arc<Database>>>>>,
    closed: AtomicBool,
    /// When the server last logged that another process holds a connection's file, by name.
    locked_logged: Mutex<BTreeMap<String, Instant>>,
}

/// The application's manager.
pub(crate) async fn manager() -> Result<Inject<Manager>> {
    laravel::resolve::<Manager>()
        .await
        .map_err(|_| Error::Query("DuckDB isn't set up: call `.duckdb()` on the application's builder".to_owned()))
}

impl Manager {
    pub(crate) fn new(config: DuckDbConfig, base_path: PathBuf, shutdown_timeout: Duration) -> Self {
        Self {
            config,
            base_path,
            shutdown_timeout,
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

    /// The open database of the connection `name`, opened now if it isn't yet. An open that
    /// fails runs again on the next call.
    pub(crate) async fn database(&self, name: &str) -> Result<Arc<Database>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Closed);
        }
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
        let cell = self.cell(name);

        let database = cell
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || Database::open(&config, path.as_deref()))
                    .await
                    .map_err(|error| Error::Query(format!("opening DuckDB failed: {error}")))?
                    .map(Arc::new)
            })
            .await?;

        Ok(Arc::clone(database))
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
