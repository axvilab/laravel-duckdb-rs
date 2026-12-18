//! The writer thread of one database. It runs writes and transactions one at a time, and owns
//! the DuckDB appenders that [`append`](crate::append) fills: appended rows wait in memory and
//! are written in batches, every `flush_every` or `flush_rows`, whichever comes first.
//!
//! Everything reaches the thread over one queue, in order, so a write sees every row appended
//! before it: the thread writes the appenders' rows before each write, and drops the
//! appenders, so a write that changes a table (DDL) never meets an appender of the old table.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use duckdb::types::Value;
use duckdb::{Appender, InterruptHandle};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};

use crate::config::ConnectionConfig;
use crate::job::Job;
use crate::{Error, Result};

/// How long a close that ran out of time waits for an interrupted write to stop.
const CUT_OFF: Duration = Duration::from_secs(1);

/// Rows for one table, as [`IntoRow`](crate::IntoRow) gave them.
pub(crate) struct Batch {
    pub(crate) table: String,
    /// The columns the values fill, or `None` for every column in the table's order.
    pub(crate) columns: Option<&'static [&'static str]>,
    pub(crate) rows: Vec<Vec<Value>>,
}

/// A transaction's next step, sent while it runs on the writer.
pub(crate) enum Step {
    Run(Job),
    /// Ends the transaction; the reply says how long the `COMMIT` or `ROLLBACK` took.
    End {
        outcome: Outcome,
        reply: oneshot::Sender<Result<Duration>>,
    },
}

/// How a transaction ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Commit,
    Rollback,
}

impl Outcome {
    /// The SQL that ends a transaction this way.
    pub(crate) const fn sql(self) -> &'static str {
        match self {
            Self::Commit => "COMMIT",
            Self::Rollback => "ROLLBACK",
        }
    }
}

/// The SQL that begins a transaction.
pub(crate) const BEGIN: &str = "BEGIN TRANSACTION";

/// A transaction waiting for the writer: it begins, answers `begun` with how long that took, and
/// runs `steps` until the last one ends it. When `steps` closes first, it rolls back.
struct Begin {
    begun: oneshot::Sender<Result<Duration>>,
    steps: tokio_mpsc::UnboundedReceiver<Step>,
}

enum Message {
    Append(Batch),
    Write(Job),
    Transaction(Begin),
    Flush(oneshot::Sender<Result<()>>),
    Close(mpsc::Sender<Result<()>>),
}

/// The writer thread and its queue.
pub(crate) struct Writer {
    sender: mpsc::Sender<Message>,
    thread: JoinHandle<()>,
    interrupt: Arc<InterruptHandle>,
    shared: Arc<Shared>,
}

/// What the callers and the thread both see.
struct Shared {
    /// Appended rows in the queue.
    queued: AtomicUsize,
    capacity: usize,
    /// Set by a close: after it, the thread drops what's still queued.
    cut_off: OnceLock<CutOff>,
}

#[derive(Debug, Clone, Copy)]
struct CutOff {
    at: Instant,
    after: Duration,
}

impl Writer {
    /// Starts the thread on `connection`. `claim` is dropped right after the connection closes.
    pub(crate) fn start<C: Send + 'static>(
        connection: duckdb::Connection,
        claim: C,
        config: &ConnectionConfig,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let interrupt = connection.interrupt_handle();
        let shared = Arc::new(Shared {
            queued: AtomicUsize::new(0),
            capacity: config.queue_rows.get(),
            cut_off: OnceLock::new(),
        });
        let flush = Flush {
            every: config.flush_every,
            rows: config.flush_rows.get(),
        };
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("duckdb-write-0".to_owned())
            .spawn(move || {
                State::new(&connection, flush).run(&receiver, &thread_shared);
                drop(connection);
                drop(claim);
            })
            .map_err(|error| Error::Query(format!("the DuckDB writer didn't start: {error}")))?;

        Ok(Self {
            sender,
            thread,
            interrupt,
            shared,
        })
    }

    /// Appended rows in the queue.
    pub(crate) fn queued_rows(&self) -> usize {
        self.shared.queued.load(Ordering::SeqCst)
    }

    /// Queues a write.
    pub(crate) fn write(&self, job: Job) -> Result<()> {
        self.send(Message::Write(job))
    }

    /// Queues rows to append, or fails with [`Error::QueueFull`] when they don't fit.
    pub(crate) fn append(&self, batch: Batch) -> Result<()> {
        let rows = batch.rows.len();
        let capacity = self.shared.capacity;
        self.shared
            .queued
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |queued| {
                queued.checked_add(rows).filter(|total| *total <= capacity)
            })
            .map_err(|_| Error::QueueFull { capacity })?;

        self.send(Message::Append(batch)).inspect_err(|_| {
            self.shared.queued.fetch_sub(rows, Ordering::SeqCst);
        })
    }

    /// Queues a flush; the answer comes once everything queued before it is written.
    pub(crate) fn flush(&self) -> Result<oneshot::Receiver<Result<()>>> {
        let (reply, answer) = oneshot::channel();
        self.send(Message::Flush(reply))?;

        Ok(answer)
    }

    /// Queues a transaction: the answer comes once it has begun, and the sender takes its steps.
    pub(crate) fn begin(&self) -> Result<(oneshot::Receiver<Result<Duration>>, tokio_mpsc::UnboundedSender<Step>)> {
        let (begun, answer) = oneshot::channel();
        let (steps, receiver) = tokio_mpsc::unbounded_channel();
        self.send(Message::Transaction(Begin { begun, steps: receiver }))?;

        Ok((answer, steps))
    }

    fn send(&self, message: Message) -> Result<()> {
        self.sender.send(message).map_err(|_| Error::Closed)
    }

    /// Lets the thread finish its queue, write the appended rows, checkpoint and close, for at
    /// most `timeout`. After that the thread drops what's still queued, its running query is
    /// interrupted, and the close fails with [`Error::Timeout`]. Blocking.
    pub(crate) fn close(self, timeout: Duration) -> Result<()> {
        let _ = self.shared.cut_off.set(CutOff {
            at: Instant::now() + timeout,
            after: timeout,
        });
        let (reply, answer) = mpsc::channel();
        self.send(Message::Close(reply))?;

        match answer.recv_timeout(timeout) {
            Ok(result) => {
                let _ = self.thread.join();
                return result;
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = self.thread.join();
                return Err(Error::Closed);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        self.interrupt.interrupt();
        if matches!(answer.recv_timeout(CUT_OFF), Err(RecvTimeoutError::Timeout)) {
            tracing::warn!(
                "the DuckDB writer didn't stop {CUT_OFF:?} after the shutdown timeout; the process ends without \
                 its checkpoint, and the next start replays the write-ahead log"
            );
        } else {
            let _ = self.thread.join();
        }

        Err(Error::Timeout(timeout))
    }
}

impl Shared {
    fn cut_off(&self) -> Option<CutOff> {
        self.cut_off
            .get()
            .copied()
            .filter(|cut_off| Instant::now() >= cut_off.at)
    }
}

/// When appended rows are written.
#[derive(Debug, Clone, Copy)]
struct Flush {
    every: Duration,
    rows: usize,
}

/// An appender for one table and set of columns.
type Key = (String, Option<&'static [&'static str]>);

/// A live appender and the rows it holds that aren't written yet.
struct Live<'c> {
    appender: Appender<'c>,
    rows: usize,
}

/// Appended rows that were lost, and the first reason.
struct Lost {
    rows: usize,
    error: String,
}

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (rows, were) = if self.rows == 1 {
            ("row", "was")
        } else {
            ("rows", "were")
        };

        write!(f, "{} {rows} appended to DuckDB {were} lost: {}", self.rows, self.error)
    }
}

/// What a close that ran out of time dropped.
#[derive(Default)]
struct Dropped {
    rows: usize,
    writes: usize,
}

/// The thread's side: the connection and its appenders.
struct State<'c> {
    connection: &'c duckdb::Connection,
    interrupt: Arc<InterruptHandle>,
    flush: Flush,
    appenders: BTreeMap<Key, Live<'c>>,
    /// Rows in the appenders.
    unflushed: usize,
    /// When the oldest unwritten row, or loss not yet logged, came.
    since: Option<Instant>,
    /// Lost rows not logged yet.
    unlogged: Option<Lost>,
    /// Lost rows the next [`flush`](crate::flush) reports.
    unreported: Option<Lost>,
    dropped: Dropped,
}

impl<'c> State<'c> {
    fn new(connection: &'c duckdb::Connection, flush: Flush) -> Self {
        Self {
            connection,
            interrupt: connection.interrupt_handle(),
            flush,
            appenders: BTreeMap::new(),
            unflushed: 0,
            since: None,
            unlogged: None,
            unreported: None,
            dropped: Dropped::default(),
        }
    }

    fn run(mut self, receiver: &mpsc::Receiver<Message>, shared: &Shared) {
        loop {
            let next = match self.due() {
                None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(due) => receiver.recv_timeout(due.saturating_duration_since(Instant::now())),
            };
            let message = match next {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    self.write_appended();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.write_appended();
                    return;
                }
            };
            if let Message::Append(batch) = &message {
                shared.queued.fetch_sub(batch.rows.len(), Ordering::SeqCst);
            }
            let handled = match shared.cut_off() {
                Some(cut_off) => self.drop_after(cut_off, message),
                None => self.handle(message),
            };
            if !handled {
                return;
            }
            if self.due().is_some_and(|due| due <= Instant::now()) {
                self.write_appended();
            }
        }
    }

    /// When the appended rows are due to be written.
    fn due(&self) -> Option<Instant> {
        self.since.map(|since| since + self.flush.every)
    }

    /// Handles a message; `false` once the database is closed.
    fn handle(&mut self, message: Message) -> bool {
        match message {
            Message::Append(batch) => {
                self.append(batch);
                if self.unflushed >= self.flush.rows {
                    self.write_appended();
                }
            }
            Message::Write(job) => {
                self.settle();
                job.run(self.connection, &self.interrupt);
            }
            Message::Transaction(begin) => {
                self.settle();
                transaction(self.connection, &self.interrupt, begin);
            }
            Message::Flush(reply) => {
                self.write_appended();
                let _ = reply.send(self.report());
            }
            Message::Close(reply) => {
                self.settle();
                let checkpointed = checkpoint(self.connection);
                let _ = reply.send(self.report().and(checkpointed));
                return false;
            }
        }

        true
    }

    /// Drops a message that came after the close's cut-off, counting what it held; `false` at
    /// the close itself.
    fn drop_after(&mut self, cut_off: CutOff, message: Message) -> bool {
        match message {
            Message::Append(batch) => self.dropped.rows += batch.rows.len(),
            Message::Write(_) | Message::Transaction(_) => self.dropped.writes += 1,
            Message::Flush(reply) => {
                let _ = reply.send(Err(Error::Closed));
            }
            Message::Close(reply) => {
                tracing::warn!(
                    rows = self.dropped.rows,
                    writes = self.dropped.writes,
                    "DuckDB closed at the shutdown timeout of {:?}: {} appended rows and {} writes still queued were \
                     dropped",
                    cut_off.after,
                    self.dropped.rows,
                    self.dropped.writes,
                );
                let _ = reply.send(Err(Error::Timeout(cut_off.after)));
                return false;
            }
        }

        true
    }

    fn append(&mut self, batch: Batch) {
        let Batch { table, columns, rows } = batch;
        let count = rows.len();
        self.since.get_or_insert_with(Instant::now);
        let key = (table, columns);
        if !self.appenders.contains_key(&key) {
            match open_appender(self.connection, &key) {
                Ok(appender) => self.appenders.insert(key.clone(), Live { appender, rows: 0 }),
                Err(error) => return self.lose(count, &error),
            };
        }
        let Some(live) = self.appenders.get_mut(&key) else {
            return;
        };

        for (done, row) in rows.into_iter().enumerate() {
            if let Err(error) = live.appender.append_row(duckdb::appender_params_from_iter(row)) {
                // A failed append leaves the appender unusable, with the rows it held.
                let held = live.rows;
                self.appenders.remove(&key);
                self.unflushed -= held;
                return self.lose(held + count - done, &error);
            }
            live.rows += 1;
            self.unflushed += 1;
        }
    }

    /// Writes the appended rows, and logs the rows lost since the last time.
    fn write_appended(&mut self) {
        let mut failed = Vec::new();
        for (key, live) in &mut self.appenders {
            if live.rows == 0 {
                continue;
            }
            if let Err(error) = live.appender.flush() {
                failed.push((key.clone(), live.rows, error));
            }
            live.rows = 0;
        }
        // A failed flush leaves the appender unusable.
        for (key, rows, error) in failed {
            self.appenders.remove(&key);
            self.lose(rows, &error);
        }
        self.unflushed = 0;
        self.since = None;

        if let Some(lost) = self.unlogged.take() {
            tracing::error!(rows = lost.rows, "{lost}");
        }
    }

    /// Writes the appended rows and drops the appenders, before a write that may change their
    /// tables.
    fn settle(&mut self) {
        self.write_appended();
        self.appenders.clear();
    }

    fn lose(&mut self, rows: usize, error: &duckdb::Error) {
        self.since.get_or_insert_with(Instant::now);
        for lost in [&mut self.unlogged, &mut self.unreported] {
            match lost {
                Some(lost) => lost.rows += rows,
                None => {
                    *lost = Some(Lost {
                        rows,
                        error: error.to_string(),
                    });
                }
            }
        }
    }

    /// The rows lost since the last report, as an error.
    fn report(&mut self) -> Result<()> {
        match self.unreported.take() {
            None => Ok(()),
            Some(lost) => Err(Error::Query(lost.to_string())),
        }
    }
}

fn open_appender<'c>(connection: &'c duckdb::Connection, (table, columns): &Key) -> duckdb::Result<Appender<'c>> {
    match columns {
        Some(columns) => connection.appender_with_columns(table, columns),
        None => connection.appender(table),
    }
}

/// Runs a transaction: begins, runs its steps, and ends as the last step says. A transaction
/// whose steps stop coming, because its caller went away, rolls back.
fn transaction(connection: &duckdb::Connection, interrupt: &Arc<InterruptHandle>, begin: Begin) {
    let Begin { begun, mut steps } = begin;
    let clock = Instant::now();
    let started = connection
        .execute_batch(BEGIN)
        .map(|()| clock.elapsed())
        .map_err(Error::from);
    let failed = started.is_err();
    let _ = begun.send(started);
    if failed {
        return;
    }

    while let Some(step) = steps.blocking_recv() {
        match step {
            Step::Run(job) => job.run(connection, interrupt),
            Step::End { outcome, reply } => {
                let _ = reply.send(end(connection, outcome));
                return;
            }
        }
    }
    let _ = connection.execute_batch("ROLLBACK");
}

/// Commits or rolls back, and returns how long that took.
fn end(connection: &duckdb::Connection, outcome: Outcome) -> Result<Duration> {
    let started = Instant::now();
    let ended = connection.execute_batch(outcome.sql());
    if let Err(error) = ended {
        // DuckDB rolls back a commit that fails; this makes sure, and fails when it already has.
        if outcome == Outcome::Commit {
            let _ = connection.execute_batch("ROLLBACK");
        }
        return Err(Error::from(error));
    }

    Ok(started.elapsed())
}

/// Writes everything in the write-ahead log into the file. A checkpoint fails while another
/// write is active; it's tried a few times, then forced, which waits for those writes.
pub(crate) fn checkpoint(connection: &duckdb::Connection) -> Result<()> {
    for _ in 0..3 {
        if connection.execute_batch("CHECKPOINT").is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    Ok(connection.execute_batch("FORCE CHECKPOINT")?)
}
