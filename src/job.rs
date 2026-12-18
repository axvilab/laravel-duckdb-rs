//! A piece of work for a DuckDB thread, and the caller's side of it: the answer, the query
//! timeout, and an interrupt when the caller stops waiting.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use duckdb::InterruptHandle;
use tokio::sync::oneshot;

use crate::{Error, Result};

type Work = Box<dyn FnOnce(&duckdb::Connection) + Send>;

/// Work for a thread, with the phase its caller watches.
pub(crate) struct Job {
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

/// The caller's side of a [`Job`].
pub(crate) struct Pending<T> {
    answer: oneshot::Receiver<Result<T>>,
    phase: Arc<Mutex<Phase>>,
}

/// A job that runs `work`, and the [`Pending`] answer its caller awaits.
pub(crate) fn job<T: Send + 'static>(
    work: impl FnOnce(&duckdb::Connection) -> Result<T> + Send + 'static,
) -> (Job, Pending<T>) {
    let (reply, answer) = oneshot::channel();
    let phase = Arc::new(Mutex::new(Phase::Waiting));
    let job = Job {
        work: Box::new(move |connection| {
            let _ = reply.send(work(connection));
        }),
        phase: Arc::clone(&phase),
    };

    (job, Pending { answer, phase })
}

impl Job {
    /// Runs the job on `connection`, unless its caller already stopped waiting. `interrupt` is
    /// the connection's, for the caller to stop the query with.
    pub(crate) fn run(self, connection: &duckdb::Connection, interrupt: &Arc<InterruptHandle>) {
        if !start(&self.phase, interrupt) {
            return;
        }
        (self.work)(connection);
        *lock(&self.phase) = Phase::Done;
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

impl<T> Pending<T> {
    /// Waits for the answer, at most `timeout` when there's one. Dropping the future interrupts
    /// the query, and so does the timeout.
    pub(crate) async fn wait(self, timeout: Option<Duration>) -> Result<T> {
        let mut guard = CancelGuard {
            phase: self.phase,
            armed: true,
        };
        let result = match timeout {
            None => self.answer.await.map_err(|_| Error::Closed),
            Some(timeout) => tokio::time::timeout(timeout, self.answer)
                .await
                .map_err(|_| Error::Timeout(timeout))
                .and_then(|answer| answer.map_err(|_| Error::Closed)),
        };
        if !matches!(result, Err(Error::Timeout(_))) {
            guard.armed = false;
        }

        result?
    }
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
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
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
