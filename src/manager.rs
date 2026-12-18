//! The application's DuckDB connections: each opens on first use and stays open until the
//! application stops.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use laravel::container::Inject;
use tokio::sync::OnceCell;

use crate::config::Storage;
use crate::database::Database;
use crate::{DuckDbConfig, Error, Result};

/// The open databases of one application, by connection name.
pub(crate) struct Manager {
    config: DuckDbConfig,
    base_path: PathBuf,
    databases: Mutex<BTreeMap<String, Arc<OnceCell<Arc<Database>>>>>,
    closed: AtomicBool,
}

/// The application's manager.
pub(crate) async fn manager() -> Result<Inject<Manager>> {
    laravel::resolve::<Manager>()
        .await
        .map_err(|_| Error::Query("DuckDB isn't set up: call `.duckdb()` on the application's builder".to_owned()))
}

impl Manager {
    pub(crate) fn new(config: DuckDbConfig, base_path: PathBuf) -> Self {
        Self {
            config,
            base_path,
            databases: Mutex::new(BTreeMap::new()),
            closed: AtomicBool::new(false),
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
        let mut databases = self.databases.lock().unwrap_or_else(PoisonError::into_inner);

        Arc::clone(databases.entry(name.to_owned()).or_default())
    }

    /// Closes every open database: checkpoints it and lets go of its file. Later queries fail
    /// with [`Error::Closed`].
    pub(crate) async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::SeqCst);
        let cells: Vec<_> = self
            .databases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let mut result = Ok(());
        for database in cells.iter().filter_map(|cell| cell.get().cloned()) {
            let closed = tokio::task::spawn_blocking(move || database.close())
                .await
                .map_err(|error| Error::Query(format!("closing DuckDB failed: {error}")))
                .and_then(|closed| closed);
            result = result.and(closed);
        }

        result
    }
}
