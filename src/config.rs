//! The `DuckDbConfig` section: the named DuckDB connections and their settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use laravel::config::Env;

use crate::Extension;

/// The name of the connection that [`DuckDbConfig::from_env`] reads from `DUCKDB_*` variables.
pub(crate) const DEFAULT_CONNECTION: &str = "default";

/// The DuckDB connections of the application.
///
/// [`from_env`](Self::from_env) reads the default connection from the environment:
///
/// | Variable | Default | Meaning |
/// | --- | --- | --- |
/// | `DUCKDB_PATH` | `storage/app/database.duckdb` | the database file, relative to the application's root, or `:memory:` |
/// | `DUCKDB_READERS` | `4` | threads that run quick reads |
/// | `DUCKDB_HEAVY_READERS` | `2` | threads that run [`heavy`](crate::Query::heavy) reads |
/// | `DUCKDB_THREADS` | DuckDB's own (one per core) | threads DuckDB may use for one query |
/// | `DUCKDB_MEMORY_LIMIT` | DuckDB's own (80% of RAM) | most memory DuckDB may use, such as `4GB` or `512MB` |
/// | `DUCKDB_MAX_TEMP_DIRECTORY_SIZE` | DuckDB's own (90% of the free disk) | most disk DuckDB may use for what doesn't fit in memory, such as `20GB` |
/// | `DUCKDB_QUERY_TIMEOUT` | none | longest a query may wait and run, in whole seconds |
/// | `DUCKDB_FLUSH_EVERY` | `1` | longest an [`append`](crate::append)ed row waits before it's written, in whole seconds |
/// | `DUCKDB_FLUSH_ROWS` | `10000` | appended rows that are written at once, without waiting for `DUCKDB_FLUSH_EVERY` |
/// | `DUCKDB_QUEUE_ROWS` | `100000` | appended rows that may wait for the writer; more fail with [`Error::QueueFull`](crate::Error::QueueFull) |
/// | `DUCKDB_EXTENSIONS` | none | [`Extension`]s to load, separated by commas, such as `postgres,icu` |
/// | `DUCKDB_EXTENSION_DIRECTORY` | DuckDB's own (`~/.duckdb/extensions`) | where extensions are installed and loaded from, relative to the application's root |
/// | `DUCKDB_ATTACH_APP_DATABASE` | `false` | attaches the application's own database as `app` when the file opens, with the `postgres`, `sqlite` or `mysql` feature |
/// | `DUCKDB_EXTERNAL_ACCESS` | `false` | lets SQL reach files outside the [allowed directories](DuckDbConfig::allow_directory), and other databases and URLs |
/// | `DUCKDB_LOCK_CONFIGURATION` | `true` | stops SQL from changing DuckDB's settings with `SET` |
///
/// Add more connections in `with_config`:
///
/// ```no_run
/// # use laravel::Application;
/// use laravel_duckdb::{ByteSize, ConnectionConfig, DuckDbConfig};
///
/// # let _ =
/// Application::configure().with_config(|config, _| {
///     config.section_mut::<DuckDbConfig>().add_connection(
///         "archive",
///         ConnectionConfig::file("storage/app/archive.duckdb").memory_limit(ByteSize::gigabytes(1)),
///     );
/// })
/// # ;
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuckDbConfig {
    /// The connection `duck::query!` uses when it names none.
    pub default: String,
    /// Every connection, by name.
    pub connections: BTreeMap<String, ConnectionConfig>,
    /// Where DuckDB installs and finds its extensions, relative to the application's root unless
    /// absolute; `None` leaves DuckDB's own, `~/.duckdb/extensions`.
    pub extension_directory: Option<PathBuf>,
    /// The directories DuckDB may read and write files in, and [`export`](crate::export) may
    /// write into, relative to the application's root unless absolute.
    pub allowed_directories: Vec<PathBuf>,
}

impl Default for DuckDbConfig {
    fn default() -> Self {
        let mut config = Self {
            default: DEFAULT_CONNECTION.to_owned(),
            connections: BTreeMap::new(),
            extension_directory: None,
            allowed_directories: vec![PathBuf::from("storage/app/exports"), PathBuf::from("storage/archive")],
        };
        config.add_connection(DEFAULT_CONNECTION, ConnectionConfig::default());

        config
    }
}

impl DuckDbConfig {
    /// The default connection, with the settings the environment sets.
    ///
    /// An invalid value is recorded in `env`, and stops the application from starting.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        let mut config = Self::default();
        config
            .connections
            .insert(DEFAULT_CONNECTION.to_owned(), ConnectionConfig::from_env(env));
        config.extension_directory = env.get("DUCKDB_EXTENSION_DIRECTORY");

        config
    }

    /// Adds the connection `name`, or replaces the one with that name.
    pub fn add_connection(&mut self, name: impl Into<String>, connection: ConnectionConfig) -> &mut Self {
        self.connections.insert(name.into(), connection);

        self
    }

    /// Lets DuckDB read and write files in `directory` and the directories below it, such as
    /// with `read_parquet`, and [`export`](crate::export) write into it. `storage/app/exports` and
    /// `storage/archive` are allowed by default.
    ///
    /// A connection with [`allow_external_access`](ConnectionConfig::allow_external_access)
    /// reaches every file, but its exports still go only into these directories.
    pub fn allow_directory(&mut self, directory: impl Into<PathBuf>) -> &mut Self {
        self.allowed_directories.push(directory.into());

        self
    }

    /// Every extension some connection loads, in name order.
    pub(crate) fn extensions(&self) -> BTreeSet<Extension> {
        self.connections
            .values()
            .flat_map(|connection| connection.extensions.iter().copied())
            .collect()
    }
}

/// Where one DuckDB database lives and how it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionConfig {
    /// The database file, or memory.
    pub storage: Storage,
    /// Whether the connection may write.
    pub access_mode: AccessMode,
    /// Threads that run quick reads.
    pub readers: NonZeroUsize,
    /// Threads that run [`heavy`](crate::Query::heavy) reads, so a slow report never holds up a
    /// quick read.
    pub heavy_readers: NonZeroUsize,
    /// Threads DuckDB may use for one query; `None` leaves DuckDB's own choice.
    pub threads: Option<NonZeroUsize>,
    /// Most memory DuckDB may use; `None` leaves DuckDB's own limit.
    pub memory_limit: Option<ByteSize>,
    /// Most disk DuckDB may use for the work that doesn't fit in memory, in a directory next to
    /// the file; `None` leaves DuckDB's own limit, 90% of the free disk.
    pub max_temp_directory_size: Option<ByteSize>,
    /// Longest a query may wait and run before it's cancelled; `None` for no limit.
    pub query_timeout: Option<Duration>,
    /// Longest an [`append`](crate::append)ed row waits in memory before it's written. Zero
    /// writes every batch as it comes.
    pub flush_every: Duration,
    /// Appended rows that are written at once, without waiting for `flush_every`.
    pub flush_rows: NonZeroUsize,
    /// Appended rows that may wait for the writer. An append that doesn't fit fails with
    /// [`Error::QueueFull`](crate::Error::QueueFull).
    pub queue_rows: NonZeroUsize,
    /// The extensions loaded as the database opens. Each must be installed first, with
    /// `duckdb:extensions:install`: DuckDB never downloads one by itself here.
    pub extensions: BTreeSet<Extension>,
    /// Whether the application's own database is attached as `app` as the database opens, as
    /// [`attach_app_database`](crate::attach_app_database) does.
    #[cfg(feature = "app-database")]
    pub attach_app_database: bool,
    /// Whether SQL may reach files outside [`DuckDbConfig::allowed_directories`], and other
    /// databases and URLs. Off, DuckDB refuses them once the database is open.
    pub external_access: bool,
    /// Whether DuckDB's settings are locked once the database is open, so SQL can't change them
    /// with `SET`.
    pub lock_configuration: bool,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self::file("storage/app/database.duckdb")
    }
}

impl ConnectionConfig {
    /// A database in `path`. A relative path starts at the application's root. DuckDB creates
    /// the file on first use when its folder exists.
    #[must_use]
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::new(Storage::File(path.into()))
    }

    /// A database that lives in memory and is gone when the application stops.
    #[must_use]
    pub fn memory() -> Self {
        Self::new(Storage::Memory)
    }

    const fn new(storage: Storage) -> Self {
        Self {
            storage,
            access_mode: AccessMode::ReadWrite,
            readers: NonZeroUsize::MIN.saturating_add(3),
            heavy_readers: NonZeroUsize::MIN.saturating_add(1),
            threads: None,
            memory_limit: None,
            max_temp_directory_size: None,
            query_timeout: None,
            flush_every: Duration::from_secs(1),
            flush_rows: NonZeroUsize::MIN.saturating_add(9_999),
            queue_rows: NonZeroUsize::MIN.saturating_add(99_999),
            extensions: BTreeSet::new(),
            #[cfg(feature = "app-database")]
            attach_app_database: false,
            external_access: false,
            lock_configuration: true,
        }
    }

    fn from_env(env: &Env) -> Self {
        let defaults = Self::default();
        let storage = env.get::<Storage>("DUCKDB_PATH").unwrap_or(defaults.storage);
        let query_timeout = env.get::<u64>("DUCKDB_QUERY_TIMEOUT").map(Duration::from_secs);
        let flush_every = env.get::<u64>("DUCKDB_FLUSH_EVERY").map(Duration::from_secs);

        Self {
            storage,
            access_mode: defaults.access_mode,
            readers: env.get("DUCKDB_READERS").unwrap_or(defaults.readers),
            heavy_readers: env.get("DUCKDB_HEAVY_READERS").unwrap_or(defaults.heavy_readers),
            threads: env.get("DUCKDB_THREADS"),
            memory_limit: env.get("DUCKDB_MEMORY_LIMIT"),
            max_temp_directory_size: env.get("DUCKDB_MAX_TEMP_DIRECTORY_SIZE"),
            query_timeout,
            flush_every: flush_every.unwrap_or(defaults.flush_every),
            flush_rows: env.get("DUCKDB_FLUSH_ROWS").unwrap_or(defaults.flush_rows),
            queue_rows: env.get("DUCKDB_QUEUE_ROWS").unwrap_or(defaults.queue_rows),
            extensions: env
                .get::<Extensions>("DUCKDB_EXTENSIONS")
                .map_or(defaults.extensions, |extensions| extensions.0),
            #[cfg(feature = "app-database")]
            attach_app_database: env
                .get("DUCKDB_ATTACH_APP_DATABASE")
                .unwrap_or(defaults.attach_app_database),
            external_access: env.get("DUCKDB_EXTERNAL_ACCESS").unwrap_or(defaults.external_access),
            lock_configuration: env
                .get("DUCKDB_LOCK_CONFIGURATION")
                .unwrap_or(defaults.lock_configuration),
        }
    }

    /// Opens the database for reading only, or for reading and writing.
    #[must_use]
    pub const fn access_mode(mut self, mode: AccessMode) -> Self {
        self.access_mode = mode;

        self
    }

    /// Runs quick reads on `readers` threads.
    #[must_use]
    pub const fn readers(mut self, readers: NonZeroUsize) -> Self {
        self.readers = readers;

        self
    }

    /// Runs [`heavy`](crate::Query::heavy) reads on `readers` threads of their own.
    #[must_use]
    pub const fn heavy_readers(mut self, readers: NonZeroUsize) -> Self {
        self.heavy_readers = readers;

        self
    }

    /// Lets DuckDB use `threads` threads for one query.
    #[must_use]
    pub const fn threads(mut self, threads: NonZeroUsize) -> Self {
        self.threads = Some(threads);

        self
    }

    /// Caps the memory DuckDB may use.
    #[must_use]
    pub const fn memory_limit(mut self, limit: ByteSize) -> Self {
        self.memory_limit = Some(limit);

        self
    }

    /// Caps the disk DuckDB may use for the work that doesn't fit in memory, such as a large
    /// sort. A query that needs more fails.
    #[must_use]
    pub const fn max_temp_directory_size(mut self, size: ByteSize) -> Self {
        self.max_temp_directory_size = Some(size);

        self
    }

    /// Cancels a query that hasn't finished `timeout` after it was sent, waiting included.
    #[must_use]
    pub const fn query_timeout(mut self, timeout: Duration) -> Self {
        self.query_timeout = Some(timeout);

        self
    }

    /// Writes appended rows at least every `every`, so none waits in memory longer. Zero writes
    /// every batch as it comes.
    #[must_use]
    pub const fn flush_every(mut self, every: Duration) -> Self {
        self.flush_every = every;

        self
    }

    /// Writes appended rows as soon as `rows` of them wait, without waiting for
    /// [`flush_every`](Self::flush_every).
    #[must_use]
    pub const fn flush_rows(mut self, rows: NonZeroUsize) -> Self {
        self.flush_rows = rows;

        self
    }

    /// Lets `rows` appended rows wait for the writer; an append that doesn't fit fails with
    /// [`Error::QueueFull`](crate::Error::QueueFull).
    #[must_use]
    pub const fn queue_rows(mut self, rows: NonZeroUsize) -> Self {
        self.queue_rows = rows;

        self
    }

    /// Loads `extension` as the database opens. Install it first with
    /// `duckdb:extensions:install`; until then, the database doesn't open, with
    /// [`Error::ExtensionNotInstalled`](crate::Error::ExtensionNotInstalled).
    #[must_use]
    pub fn extension(mut self, extension: Extension) -> Self {
        self.extensions.insert(extension);

        self
    }

    /// Attaches the application's own database as `app`, read-only, as the database opens, as
    /// [`attach_app_database`](crate::attach_app_database) does.
    #[cfg(feature = "app-database")]
    #[must_use]
    pub const fn attach_app_database(mut self) -> Self {
        self.attach_app_database = true;

        self
    }

    /// Lets SQL reach every file, other databases and URLs, as DuckDB does by itself. Without
    /// it, SQL reaches only the files in [`DuckDbConfig::allowed_directories`], and nothing
    /// outside once the database is open.
    #[must_use]
    pub const fn allow_external_access(mut self) -> Self {
        self.external_access = true;

        self
    }

    /// Lets SQL change DuckDB's settings with `SET`, such as `SET threads = 2`. Without it, the
    /// settings are locked once the database is open, except `schema` and `search_path`.
    #[must_use]
    pub const fn unlock_configuration(mut self) -> Self {
        self.lock_configuration = false;

        self
    }
}

/// `DUCKDB_EXTENSIONS`: extensions separated by commas.
struct Extensions(BTreeSet<Extension>);

impl FromStr for Extensions {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

/// Where a database lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    /// A file, relative to the application's root unless absolute.
    File(PathBuf),
    /// Memory: written as `:memory:` in `DUCKDB_PATH`.
    Memory,
}

impl FromStr for Storage {
    type Err = std::convert::Infallible;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == ":memory:" {
            return Ok(Self::Memory);
        }

        Ok(Self::File(PathBuf::from(value)))
    }
}

/// Whether a connection may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccessMode {
    /// Reads and writes. Only one process can hold a file open this way.
    #[default]
    ReadWrite,
    /// Reads only. Several processes can read a file this way, while none writes it.
    ReadOnly,
}

impl AccessMode {
    pub(crate) const fn to_duckdb(self) -> duckdb::AccessMode {
        match self {
            Self::ReadWrite => duckdb::AccessMode::ReadWrite,
            Self::ReadOnly => duckdb::AccessMode::ReadOnly,
        }
    }
}

/// An amount of memory or disk, in bytes, such as [`ConnectionConfig::memory_limit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSize(u64);

impl ByteSize {
    /// `bytes` bytes.
    #[must_use]
    pub const fn bytes(bytes: u64) -> Self {
        Self(bytes)
    }

    /// `megabytes` megabytes of 1 000 000 bytes, as DuckDB counts them.
    #[must_use]
    pub const fn megabytes(megabytes: u64) -> Self {
        Self(megabytes.saturating_mul(1_000_000))
    }

    /// `gigabytes` gigabytes of 1 000 000 000 bytes, as DuckDB counts them.
    #[must_use]
    pub const fn gigabytes(gigabytes: u64) -> Self {
        Self(gigabytes.saturating_mul(1_000_000_000))
    }

    /// The limit in bytes.
    #[must_use]
    pub const fn as_bytes(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}B", self.0)
    }
}

/// Reads `4GB`, `512MB`, `64KB`, `100B` or a plain number of bytes; `GiB`, `MiB` and `KiB` count
/// in powers of 1024.
impl FromStr for ByteSize {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        let split = value.find(|c: char| !c.is_ascii_digit()).unwrap_or(value.len());
        let (number, unit) = value.split_at(split);
        let number: u64 = number
            .parse()
            .map_err(|_| format!("`{value}` isn't a size such as `4GB` or `512MB`"))?;
        let factor: u64 = match unit.trim().to_ascii_uppercase().as_str() {
            "" | "B" => 1,
            "KB" => 1_000,
            "MB" => 1_000_000,
            "GB" => 1_000_000_000,
            "TB" => 1_000_000_000_000,
            "KIB" => 1 << 10,
            "MIB" => 1 << 20,
            "GIB" => 1 << 30,
            "TIB" => 1 << 40,
            _ => return Err(format!("`{unit}` isn't a unit of size; use B, KB, MB, GB or TB")),
        };

        number
            .checked_mul(factor)
            .map(Self)
            .ok_or_else(|| format!("`{value}` is more than can be counted"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_decimal_and_binary_units() {
        assert_eq!("4GB".parse(), Ok(ByteSize::gigabytes(4)));
        assert_eq!("512 mb".parse(), Ok(ByteSize::megabytes(512)));
        assert_eq!("2GiB".parse(), Ok(ByteSize::bytes(2 << 30)));
        assert_eq!("1000".parse(), Ok(ByteSize::bytes(1000)));
        assert!("lots".parse::<ByteSize>().is_err());
        assert!("4 parsecs".parse::<ByteSize>().is_err());
        assert_eq!(ByteSize::megabytes(3).to_string(), "3000000B");
    }

    #[test]
    fn the_default_connection_reads_the_environment() {
        let env = Env::from_iter([
            ("DUCKDB_PATH", ":memory:"),
            ("DUCKDB_READERS", "8"),
            ("DUCKDB_HEAVY_READERS", "3"),
            ("DUCKDB_THREADS", "2"),
            ("DUCKDB_MEMORY_LIMIT", "1GB"),
            ("DUCKDB_QUERY_TIMEOUT", "30"),
            ("DUCKDB_FLUSH_EVERY", "5"),
            ("DUCKDB_FLUSH_ROWS", "500"),
            ("DUCKDB_QUEUE_ROWS", "2000"),
            ("DUCKDB_MAX_TEMP_DIRECTORY_SIZE", "20GB"),
            ("DUCKDB_EXTERNAL_ACCESS", "true"),
            ("DUCKDB_LOCK_CONFIGURATION", "false"),
        ]);
        let config = DuckDbConfig::from_env(&env);
        let connection = &config.connections[DEFAULT_CONNECTION];

        assert!(env.validate().is_ok());
        assert_eq!(connection.storage, Storage::Memory);
        assert_eq!(connection.readers.get(), 8);
        assert_eq!(connection.heavy_readers.get(), 3);
        assert_eq!(connection.threads.map(NonZeroUsize::get), Some(2));
        assert_eq!(connection.memory_limit, Some(ByteSize::gigabytes(1)));
        assert_eq!(connection.query_timeout, Some(Duration::from_secs(30)));
        assert_eq!(connection.flush_every, Duration::from_secs(5));
        assert_eq!(connection.flush_rows.get(), 500);
        assert_eq!(connection.queue_rows.get(), 2000);
        assert_eq!(connection.max_temp_directory_size, Some(ByteSize::gigabytes(20)));
        assert!(connection.external_access);
        assert!(!connection.lock_configuration);
    }

    #[test]
    fn connections_are_closed_to_the_outside_by_default() {
        let connection = ConnectionConfig::memory();
        let config = DuckDbConfig::default();

        assert!(!connection.external_access);
        assert!(connection.lock_configuration);
        assert_eq!(
            config.allowed_directories,
            [PathBuf::from("storage/app/exports"), PathBuf::from("storage/archive")]
        );
    }

    #[test]
    fn appends_flush_every_second_or_ten_thousand_rows_by_default() {
        let connection = ConnectionConfig::memory();

        assert_eq!(connection.flush_every, Duration::from_secs(1));
        assert_eq!(connection.flush_rows.get(), 10_000);
        assert_eq!(connection.queue_rows.get(), 100_000);
    }

    #[test]
    fn invalid_values_stop_the_application() {
        let env = Env::from_iter([
            ("DUCKDB_READERS", "0"),
            ("DUCKDB_MEMORY_LIMIT", "lots"),
            ("DUCKDB_FLUSH_EVERY", "250ms"),
            ("DUCKDB_QUEUE_ROWS", "0"),
        ]);
        let config = DuckDbConfig::from_env(&env);
        let problems = env.validate().expect_err("the values are invalid").to_string();

        for variable in [
            "DUCKDB_READERS",
            "DUCKDB_MEMORY_LIMIT",
            "DUCKDB_FLUSH_EVERY",
            "DUCKDB_QUEUE_ROWS",
        ] {
            assert!(problems.contains(variable), "{variable}: {problems}");
        }
        assert_eq!(config.connections[DEFAULT_CONNECTION].readers.get(), 4);
    }
}
