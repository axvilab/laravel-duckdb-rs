//! One open DuckDB database: a writer thread, a lane of quick readers and a lane of heavy
//! readers, each thread with its own connection to the same database. Work reaches the threads
//! over channels; a caller that stops waiting interrupts its query.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use duckdb::{Config, InterruptHandle};
use tokio::sync::{mpsc, oneshot};

use crate::config::ConnectionConfig;
use crate::{Error, Result};

/// Which threads run a piece of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    Writer,
    Reader,
    Heavy,
}

type Work = Box<dyn FnOnce(&duckdb::Connection) + Send>;

struct Job {
    work: Work,
    phase: Arc<Mutex<Phase>>,
}

/// Where a job is, so that dropping its caller interrupts only that job's query.
enum Phase {
    Waiting,
    Running(Arc<InterruptHandle>),
    /// The caller stopped waiting before the job started.
    Abandoned,
    Done,
}

/// The threads of one lane, fed from one queue.
struct Workers {
    sender: mpsc::UnboundedSender<Job>,
    threads: Vec<JoinHandle<()>>,
    interrupts: Vec<Arc<InterruptHandle>>,
}

/// An open database and its threads.
pub(crate) struct Database {
    query_timeout: Option<Duration>,
    lanes: Mutex<Option<Lanes>>,
    closing: Arc<AtomicBool>,
}

struct Lanes {
    writer: Workers,
    readers: Workers,
    heavy: Workers,
}

impl Database {
    /// Opens the database and starts its threads. Blocking: it may replay the write-ahead log.
    ///
    /// `path` is the file's absolute path, or `None` for a database in memory.
    pub(crate) fn open(config: &ConnectionConfig, path: Option<&Path>) -> Result<Self> {
        let claim = path.map(FileClaim::take).transpose()?;
        let connection = connect(config, path)?;
        let closing = Arc::new(AtomicBool::new(false));
        let readers = Workers::start("duckdb-read", &connection, config.readers.get(), &closing)?;
        let heavy = Workers::start("duckdb-heavy", &connection, config.heavy_readers.get(), &closing)?;
        // The writer keeps the first connection and the claim on the file, and closes both last.
        let writer = Workers::spawn(
            "duckdb-write",
            vec![connection],
            &Arc::new(AtomicBool::new(false)),
            claim,
        )?;

        Ok(Self {
            query_timeout: config.query_timeout,
            lanes: Mutex::new(Some(Lanes { writer, readers, heavy })),
            closing,
        })
    }

    /// Runs `work` on a thread of `lane` and returns its result. Dropping the future interrupts
    /// the query, and so does the connection's query timeout.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        lane: Lane,
        work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, answer) = oneshot::channel();
        let phase = Arc::new(Mutex::new(Phase::Waiting));
        let job = Job {
            work: Box::new(move |connection| {
                let _ = reply.send(work(connection));
            }),
            phase: Arc::clone(&phase),
        };
        self.send(lane, job)?;

        let mut guard = CancelGuard { phase, armed: true };
        let result = match self.query_timeout {
            None => answer.await.map_err(|_| Error::Closed),
            Some(timeout) => tokio::time::timeout(timeout, answer)
                .await
                .map_err(|_| Error::Timeout(timeout))
                .and_then(|answer| answer.map_err(|_| Error::Closed)),
        };
        if !matches!(result, Err(Error::Timeout(_))) {
            guard.armed = false;
        }

        result?
    }

    fn send(&self, lane: Lane, job: Job) -> Result<()> {
        let lanes = lock(&self.lanes);
        let lanes = lanes.as_ref().ok_or(Error::Closed)?;
        let workers = match lane {
            Lane::Writer => &lanes.writer,
            Lane::Reader => &lanes.readers,
            Lane::Heavy => &lanes.heavy,
        };

        workers.sender.send(job).map_err(|_| Error::Closed)
    }

    /// Stops the readers (queued reads fail with [`Error::Closed`], running ones are
    /// interrupted), lets the writer finish its queue, checkpoints and closes. Blocking.
    pub(crate) fn close(&self) -> Result<()> {
        let Some(lanes) = lock(&self.lanes).take() else {
            return Ok(());
        };
        self.closing.store(true, Ordering::SeqCst);
        lanes.readers.stop();
        lanes.heavy.stop();

        let (reply, answer) = oneshot::channel();
        let close = Job {
            work: Box::new(move |connection| {
                let _ = reply.send(checkpoint(connection));
            }),
            phase: Arc::new(Mutex::new(Phase::Waiting)),
        };
        let sent = lanes.writer.sender.send(close);
        lanes.writer.join();
        sent.map_err(|_| Error::Closed)?;

        answer.blocking_recv().map_err(|_| Error::Closed)?
    }
}

/// A database dropped without [`Database::close`] ends its threads without a checkpoint; the
/// next open replays the write-ahead log.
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

/// Opens the first connection with the configured settings.
fn connect(config: &ConnectionConfig, path: Option<&Path>) -> Result<duckdb::Connection> {
    let mut settings = Config::default().access_mode(config.access_mode.to_duckdb())?;
    if let Some(threads) = config.threads {
        settings = settings.threads(i64::try_from(threads.get()).unwrap_or(i64::MAX))?;
    }
    if let Some(limit) = config.memory_limit {
        settings = settings.max_memory(&limit.to_string())?;
    }

    let Some(path) = path else {
        return Ok(duckdb::Connection::open_in_memory_with_flags(settings)?);
    };

    duckdb::Connection::open_with_flags(path, settings).map_err(|error| Error::opening(&error, path))
}

/// Writes everything in the write-ahead log into the file. A checkpoint fails while another
/// write is active; it's tried a few times, then forced, which waits for those writes.
fn checkpoint(connection: &duckdb::Connection) -> Result<()> {
    for _ in 0..3 {
        if connection.execute_batch("CHECKPOINT").is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    Ok(connection.execute_batch("FORCE CHECKPOINT")?)
}

impl Workers {
    /// Starts `count` threads, each with its own connection to `first`'s database.
    fn start(name: &str, first: &duckdb::Connection, count: usize, closing: &Arc<AtomicBool>) -> Result<Self> {
        let connections = (0..count)
            .map(|_| first.try_clone())
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Self::spawn(name, connections, closing, None)
    }

    /// Starts one thread per connection. The first thread keeps `claim` until its connection
    /// is closed.
    fn spawn(
        name: &str,
        connections: Vec<duckdb::Connection>,
        closing: &Arc<AtomicBool>,
        mut claim: Option<FileClaim>,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::unbounded_channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        let mut threads = Vec::with_capacity(connections.len());
        let mut interrupts = Vec::with_capacity(connections.len());
        for (number, connection) in connections.into_iter().enumerate() {
            interrupts.push(connection.interrupt_handle());
            let receiver = Arc::clone(&receiver);
            let closing = Arc::clone(closing);
            let claim = claim.take();
            let thread = std::thread::Builder::new()
                .name(format!("{name}-{number}"))
                .spawn(move || {
                    work_loop(&connection, &receiver, &closing);
                    drop(connection);
                    drop(claim);
                })
                .map_err(|error| Error::Query(format!("a DuckDB thread didn't start: {error}")))?;
            threads.push(thread);
        }

        Ok(Self {
            sender,
            threads,
            interrupts,
        })
    }

    /// Ends the threads: queued jobs are dropped and running queries interrupted.
    fn stop(self) {
        for interrupt in &self.interrupts {
            interrupt.interrupt();
        }
        self.join();
    }

    fn join(self) {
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
        if !start(&job.phase, &interrupt) {
            continue;
        }
        (job.work)(connection);
        *lock(&job.phase) = Phase::Done;
    }
}

/// Marks the job running; `false` when its caller already stopped waiting.
fn start(phase: &Mutex<Phase>, interrupt: &Arc<InterruptHandle>) -> bool {
    let mut phase = lock(phase);
    if matches!(*phase, Phase::Abandoned) {
        return false;
    }
    *phase = Phase::Running(Arc::clone(interrupt));

    true
}

/// Interrupts the job's query when its caller stops waiting for the answer. DuckDB ignores an
/// interrupt that comes after the query ended, so a late one can't hit the thread's next job.
struct CancelGuard {
    phase: Arc<Mutex<Phase>>,
    armed: bool,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut phase = lock(&self.phase);
        match &*phase {
            Phase::Waiting => *phase = Phase::Abandoned,
            Phase::Running(interrupt) => interrupt.interrupt(),
            Phase::Abandoned | Phase::Done => {}
        }
    }
}

/// Locks `mutex`; a thread that panicked while holding it left nothing half-written.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    /// The cancel guard may interrupt just after its query ended. That must not reach the
    /// thread's next query.
    #[test]
    fn an_interrupt_between_queries_does_not_reach_the_next_query() {
        let connection = duckdb::Connection::open_in_memory().expect("DuckDB opens");
        let mut statement = connection.prepare("SELECT 1").expect("the SQL prepares");

        connection.interrupt_handle().interrupt();
        let next = statement.query_row([], |row| row.get::<_, i32>(0));

        assert_eq!(next.ok(), Some(1));
    }
}
