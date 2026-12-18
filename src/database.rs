//! One open DuckDB database: a writer thread, a lane of quick readers and a lane of heavy
//! readers, each thread with its own connection to the same database. Work reaches the threads
//! over channels; a caller that stops waiting interrupts its query.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use duckdb::{Config, InterruptHandle};
use tokio::sync::mpsc;

use crate::config::ConnectionConfig;
use crate::extension;
use crate::function::{self, Function};
use crate::job::{Job, Pending, job, lock};
use crate::sql::literal;
use crate::trace::Listeners;
use crate::writer::{Batch, Step, Writer};
use crate::{Error, Result};

/// Which threads run a piece of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    Writer,
    Reader,
    Heavy,
}

/// The threads of one lane of readers, fed from one queue.
struct Workers {
    sender: mpsc::UnboundedSender<Job>,
    threads: Vec<JoinHandle<()>>,
    interrupts: Vec<Arc<InterruptHandle>>,
}

/// What sets up a database that just opened, before anything else reaches it, such as
/// attaching the application's database.
pub(crate) type Preparation = Box<dyn FnOnce(&duckdb::Connection) -> Result<()> + Send>;

/// Everything a database opens with.
pub(crate) struct Opening {
    /// The connection's name.
    pub(crate) name: String,
    pub(crate) config: ConnectionConfig,
    /// The file's absolute path, or `None` for a database in memory.
    pub(crate) path: Option<PathBuf>,
    /// Where extensions are installed, or `None` for DuckDB's own directory.
    pub(crate) extensions: Option<PathBuf>,
    /// The absolute directories SQL may reach files in, without external access.
    pub(crate) allowed_directories: Vec<PathBuf>,
    pub(crate) listeners: Listeners,
    /// The Rust functions SQL calls.
    pub(crate) functions: Vec<Function>,
    pub(crate) prepare: Preparation,
}

/// An open database and its threads.
pub(crate) struct Database {
    name: String,
    listeners: Listeners,
    query_timeout: Option<Duration>,
    lanes: Mutex<Option<Lanes>>,
    closing: Arc<AtomicBool>,
}

struct Lanes {
    writer: Writer,
    readers: Workers,
    heavy: Workers,
}

impl Database {
    /// Opens the database, loads its extensions, registers its functions, prepares it, closes it
    /// to the outside as its config says, and starts its threads. Blocking: it may replay the write-ahead log.
    pub(crate) fn open(opening: Opening) -> Result<Self> {
        let Opening {
            name,
            config,
            path,
            extensions,
            allowed_directories,
            listeners,
            functions,
            prepare,
        } = opening;
        let claim = path.as_deref().map(FileClaim::take).transpose()?;
        let connection = connect(&config, path.as_deref(), extensions.as_deref())?;
        for extension in &config.extensions {
            extension::load(&connection, *extension)?;
        }
        // Registered once, in the database's catalog, they reach every connection cloned below.
        function::register(&connection, &functions)?;
        prepare(&connection)?;
        close_off(&connection, &config, &allowed_directories)?;
        let closing = Arc::new(AtomicBool::new(false));
        let readers = Workers::start("duckdb-read", &connection, config.readers.get(), &closing)?;
        let heavy = Workers::start("duckdb-heavy", &connection, config.heavy_readers.get(), &closing)?;
        // The writer keeps the first connection and the claim on the file, and closes both last.
        let writer = Writer::start(connection, claim, &config)?;

        Ok(Self {
            name,
            listeners,
            query_timeout: config.query_timeout,
            lanes: Mutex::new(Some(Lanes { writer, readers, heavy })),
            closing,
        })
    }

    /// The name of the connection the database belongs to.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The application's query listeners.
    pub(crate) const fn listeners(&self) -> &Listeners {
        &self.listeners
    }

    /// How long a query may wait and run.
    pub(crate) const fn query_timeout(&self) -> Option<Duration> {
        self.query_timeout
    }

    /// Runs `work` on a thread of `lane` and returns its result. Dropping the future interrupts
    /// the query, and so does the connection's query timeout. A write runs after the rows
    /// appended before it are written.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        lane: Lane,
        work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (job, pending): (Job, Pending<T>) = job(work);
        self.with_lanes(|lanes| match lane {
            Lane::Writer => lanes.writer.write(job),
            Lane::Reader => lanes.readers.send(job),
            Lane::Heavy => lanes.heavy.send(job),
        })?;

        pending.wait(self.query_timeout).await
    }

    /// Queues rows for the writer to append.
    pub(crate) fn append(&self, batch: Batch) -> Result<()> {
        self.with_lanes(|lanes| lanes.writer.append(batch))
    }

    /// Appended rows waiting for the writer.
    pub(crate) fn queued_rows(&self) -> Result<usize> {
        self.with_lanes(|lanes| Ok(lanes.writer.queued_rows()))
    }

    /// Waits until everything queued for the writer before it is written.
    pub(crate) async fn flush(&self) -> Result<()> {
        let answer = self.with_lanes(|lanes| lanes.writer.flush())?;

        answer.await.map_err(|_| Error::Closed)?
    }

    /// Begins a transaction on the writer, once the writes queued before it are done, and
    /// returns the sender of its steps, and how long `BEGIN` took.
    pub(crate) async fn begin(&self) -> Result<(mpsc::UnboundedSender<Step>, Duration)> {
        let (begun, steps) = self.with_lanes(|lanes| lanes.writer.begin())?;
        let begun = match self.query_timeout {
            None => begun.await,
            Some(timeout) => tokio::time::timeout(timeout, begun)
                .await
                .map_err(|_| Error::Timeout(timeout))?,
        };
        let took = begun.map_err(|_| Error::Closed)??;

        Ok((steps, took))
    }

    fn with_lanes<T>(&self, use_lanes: impl FnOnce(&Lanes) -> Result<T>) -> Result<T> {
        let lanes = lock(&self.lanes);

        use_lanes(lanes.as_ref().ok_or(Error::Closed)?)
    }

    /// Stops the readers (queued reads fail with [`Error::Closed`], running ones are
    /// interrupted), lets the writer finish its queue, write the appended rows, checkpoint and
    /// close, for at most `timeout`. Blocking.
    pub(crate) fn close(&self, timeout: Duration) -> Result<()> {
        let Some(lanes) = lock(&self.lanes).take() else {
            return Ok(());
        };
        self.closing.store(true, Ordering::SeqCst);
        lanes.readers.stop();
        lanes.heavy.stop();

        lanes.writer.close(timeout)
    }
}

/// A database dropped without [`Database::close`] ends its threads: the writer writes the rows
/// appended so far, without a checkpoint, and the next open replays the write-ahead log.
impl Drop for Database {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        drop(lock(&self.lanes).take());
    }
}

/// The files this process has open. DuckDB's lock is per process, so it doesn't stop a second
/// database in the same process from opening a file, and two would overwrite each other's
/// writes.
static OPEN_FILES: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// This process's hold on a file, released on drop.
struct FileClaim(PathBuf);

impl FileClaim {
    fn take(path: &Path) -> Result<Self> {
        if !lock(&OPEN_FILES).insert(path.to_owned()) {
            return Err(Error::Locked {
                pid: Some(std::process::id()),
                path: path.to_owned(),
            });
        }

        Ok(Self(path.to_owned()))
    }
}

impl Drop for FileClaim {
    fn drop(&mut self) {
        lock(&OPEN_FILES).remove(&self.0);
    }
}

/// The settings every DuckDB database here opens with: extensions are never downloaded or
/// loaded by themselves, and come from `extensions` when it's set.
pub(crate) fn settings(extensions: Option<&Path>) -> Result<Config> {
    let settings = Config::default().enable_autoload_extension(false)?;
    let Some(directory) = extensions else {
        return Ok(settings);
    };

    Ok(settings.with("extension_directory", directory.to_string_lossy())?)
}

/// A database of its own in memory, for work that needs no file, such as installing
/// extensions or copying one database into another.
pub(crate) fn standalone(extensions: Option<&Path>) -> Result<duckdb::Connection> {
    Ok(duckdb::Connection::open_in_memory_with_flags(settings(extensions)?)?)
}

/// Runs blocking DuckDB work on Tokio's blocking threads.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::Query(format!("a DuckDB task failed: {error}")))?
}

/// Opens the first connection with the configured settings.
fn connect(config: &ConnectionConfig, path: Option<&Path>, extensions: Option<&Path>) -> Result<duckdb::Connection> {
    let mut settings = settings(extensions)?.access_mode(config.access_mode.to_duckdb())?;
    if let Some(threads) = config.threads {
        settings = settings.threads(i64::try_from(threads.get()).unwrap_or(i64::MAX))?;
    }
    if let Some(limit) = config.memory_limit {
        settings = settings.max_memory(&limit.to_string())?;
    }
    if let Some(size) = config.max_temp_directory_size {
        settings = settings.with("max_temp_directory_size", size.to_string())?;
    }

    let Some(path) = path else {
        return Ok(duckdb::Connection::open_in_memory_with_flags(settings)?);
    };

    duckdb::Connection::open_with_flags(path, settings).map_err(|error| Error::opening(&error, path))
}

/// Closes the open database to the outside as `config` says: without external access, SQL
/// reaches only the files in `allowed_directories`, the database's own files and its temporary
/// directory, and no other database or URL; with the configuration locked, SQL can't change
/// DuckDB's settings. Both last until the database closes, for every connection to it.
fn close_off(
    connection: &duckdb::Connection,
    config: &ConnectionConfig,
    allowed_directories: &[PathBuf],
) -> Result<()> {
    if !config.external_access {
        if !allowed_directories.is_empty() {
            let directories: Vec<_> = allowed_directories
                .iter()
                .map(|directory| literal(&directory.to_string_lossy()))
                .collect();
            connection.execute_batch(&format!("SET allowed_directories = [{}]", directories.join(", ")))?;
        }
        connection.execute_batch("SET enable_external_access = false")?;
    }
    if config.lock_configuration {
        connection.execute_batch("SET lock_configuration = true")?;
    }

    Ok(())
}

impl Workers {
    /// Starts `count` threads, each with its own connection to `first`'s database.
    fn start(name: &str, first: &duckdb::Connection, count: usize, closing: &Arc<AtomicBool>) -> Result<Self> {
        let (sender, receiver) = mpsc::unbounded_channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        let mut threads = Vec::with_capacity(count);
        let mut interrupts = Vec::with_capacity(count);
        for number in 0..count {
            let connection = first.try_clone()?;
            interrupts.push(connection.interrupt_handle());
            let receiver = Arc::clone(&receiver);
            let closing = Arc::clone(closing);
            let thread = std::thread::Builder::new()
                .name(format!("{name}-{number}"))
                .spawn(move || work_loop(&connection, &receiver, &closing))
                .map_err(|error| Error::Query(format!("a DuckDB thread didn't start: {error}")))?;
            threads.push(thread);
        }

        Ok(Self {
            sender,
            threads,
            interrupts,
        })
    }

    fn send(&self, job: Job) -> Result<()> {
        self.sender.send(job).map_err(|_| Error::Closed)
    }

    /// Ends the threads: queued jobs are dropped and running queries interrupted.
    fn stop(self) {
        for interrupt in &self.interrupts {
            interrupt.interrupt();
        }
        drop(self.sender);
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

fn work_loop(connection: &duckdb::Connection, receiver: &Mutex<mpsc::UnboundedReceiver<Job>>, closing: &AtomicBool) {
    let interrupt = connection.interrupt_handle();
    loop {
        // Only one thread waits on the queue at a time; the others wait for the lock.
        let Some(job) = lock(receiver).blocking_recv() else {
            return;
        };
        if closing.load(Ordering::SeqCst) {
            continue;
        }
        job.run(connection, &interrupt);
    }
}
