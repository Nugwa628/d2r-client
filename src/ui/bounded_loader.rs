//! One bounded background worker (single thread, bounded queue, generation-cancelled jobs) for the info panels' file work.
use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Jobs the queue holds (running job excluded); a submit past it is refused.
pub const MAX_QUEUED_JOBS: usize = 32;
const READ_CHUNK: usize = 64 * 1024;

/// A cancellation generation (`Arc<AtomicU64>`); cloning shares it.
#[derive(Clone, Debug, Default)]
pub struct Lane(Arc<AtomicU64>);

impl Lane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Supersedes every ticket issued before and returns the ticket of the new generation.
    pub fn next(&self) -> Ticket {
        let generation = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Ticket { lane: Arc::clone(&self.0), generation }
    }

    /// Supersedes every ticket issued so far.
    pub fn cancel(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// The right of a job to go on: valid until its lane moves to a later generation.
#[derive(Clone, Debug)]
pub struct Ticket {
    lane: Arc<AtomicU64>,
    generation: u64,
}

impl Ticket {
    pub fn is_current(&self) -> bool {
        self.lane.load(Ordering::SeqCst) == self.generation
    }
}

type Task = Box<dyn FnOnce(&Ticket) + Send>;

struct Job {
    ticket: Ticket,
    run: Task,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    closed: AtomicBool,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, VecDeque<Job>> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

enum Worker {
    Idle,
    Running,
    Failed(String),
}

struct Inner {
    shared: Arc<Shared>,
    worker: Mutex<Worker>,
    capacity: usize,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
    }
}

/// The shared handle of the worker; the thread ends when the last handle is dropped.
#[derive(Clone)]
pub struct BoundedLoader(Arc<Inner>);

impl Default for BoundedLoader {
    fn default() -> Self {
        Self::with_capacity(MAX_QUEUED_JOBS)
    }
}

impl BoundedLoader {
    pub fn with_capacity(capacity: usize) -> Self {
        let shared = Arc::new(Shared { queue: Mutex::new(VecDeque::new()), wake: Condvar::new(), closed: AtomicBool::new(false) });
        BoundedLoader(Arc::new(Inner { shared, worker: Mutex::new(Worker::Idle), capacity }))
    }

    fn ensure_worker(&self) -> Result<(), String> {
        let mut worker = self.0.worker.lock().unwrap_or_else(|e| e.into_inner());
        match &*worker {
            Worker::Running => return Ok(()),
            Worker::Failed(why) => return Err(why.clone()),
            Worker::Idle => {}
        }
        let shared = Arc::clone(&self.0.shared);
        match std::thread::Builder::new().name("info-panel-loader".to_owned()).spawn(move || run_worker(&shared)) {
            Ok(_) => {
                *worker = Worker::Running;
                Ok(())
            }
            Err(e) => {
                let why = format!("cannot start the loader: {e}");
                *worker = Worker::Failed(why.clone());
                Err(why)
            }
        }
    }

    /// Queues `run` under `ticket` after dropping superseded jobs; a still full queue refuses it, and a job dropped unrun disconnects its reply channel.
    pub fn submit(&self, ticket: Ticket, run: impl FnOnce(&Ticket) + Send + 'static) -> Result<(), String> {
        self.ensure_worker()?;
        let mut queue = self.0.shared.queue();
        queue.retain(|job| job.ticket.is_current());
        if queue.len() >= self.0.capacity {
            return Err(format!("the loader queue is full ({} jobs)", self.0.capacity));
        }
        queue.push_back(Job { ticket, run: Box::new(run) });
        drop(queue);
        self.0.shared.wake.notify_one();
        Ok(())
    }

    /// Drops the queued jobs whose ticket is superseded, closing what they hold (open files) now instead of at the next submit.
    pub fn purge(&self) {
        self.0.shared.queue().retain(|job| job.ticket.is_current());
    }

    /// Jobs waiting (not the running one).
    pub fn queued(&self) -> usize {
        self.0.shared.queue().len()
    }
}

fn run_worker(shared: &Shared) {
    loop {
        let job = {
            let mut queue = shared.queue();
            loop {
                if shared.closed.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(job) = queue.pop_front() {
                    break job;
                }
                queue = shared.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        };
        if job.ticket.is_current() {
            let Job { ticket, run } = job;
            let _ = panic::catch_unwind(AssertUnwindSafe(|| run(&ticket)));
        }
    }
}

/// Why [`read_limited`] gave no bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    Cancelled,
    TooLarge(u64),
    Io(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "cancelled"),
            Self::TooLarge(limit) => write!(f, "larger than {limit} bytes"),
            Self::Io(e) => write!(f, "cannot read: {e}"),
        }
    }
}

/// Reads `file` whole in chunks, asking `cancelled` before each; more than `limit` bytes fail (the read stops one byte past it).
pub fn read_limited(file: File, limit: u64, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>, ReadError> {
    let mut reader = file.take(limit.saturating_add(1));
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    loop {
        if cancelled() {
            return Err(ReadError::Cancelled);
        }
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ReadError::Io(e.to_string())),
        }
    }
    if bytes.len() as u64 > limit {
        return Err(ReadError::TooLarge(limit));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(30);

    #[test]
    fn jobs_run_in_order_on_one_thread() {
        let loader = BoundedLoader::default();
        let (tx, rx) = mpsc::channel();
        for n in 0..5 {
            let tx = tx.clone();
            loader.submit(Lane::new().next(), move |_| tx.send((n, std::thread::current().id())).unwrap()).unwrap();
        }
        let got: Vec<_> = (0..5).map(|_| rx.recv_timeout(WAIT).unwrap()).collect();
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
        assert!(got.iter().all(|g| g.1 == got[0].1), "one worker thread runs every job");
        assert_ne!(got[0].1, std::thread::current().id());
    }

    #[test]
    fn a_superseded_queued_job_never_runs() {
        let loader = BoundedLoader::default();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel();
        let blocker = Lane::new();
        loader.submit(blocker.next(), move |_| {
            started_tx.send(()).unwrap();
            let _ = gate_rx.recv_timeout(WAIT);
        })
        .unwrap();
        started_rx.recv_timeout(WAIT).unwrap();
        let lane = Lane::new();
        let (tx, rx) = mpsc::channel();
        let old = tx.clone();
        loader.submit(lane.next(), move |_| old.send("old").unwrap()).unwrap();
        loader.submit(lane.next(), move |_| tx.send("new").unwrap()).unwrap();
        assert_eq!(loader.queued(), 1, "the superseded job left the queue at the next submit");
        gate_tx.send(()).unwrap();
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "new");
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "the old job never ran");
    }

    #[test]
    fn a_running_job_sees_its_ticket_superseded() {
        let loader = BoundedLoader::default();
        let lane = Lane::new();
        let (started_tx, started_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        loader.submit(lane.next(), move |ticket| {
            started_tx.send(()).unwrap();
            go_rx.recv_timeout(WAIT).unwrap();
            done_tx.send(ticket.is_current()).unwrap();
        })
        .unwrap();
        started_rx.recv_timeout(WAIT).unwrap();
        lane.cancel();
        go_tx.send(()).unwrap();
        assert!(!done_rx.recv_timeout(WAIT).unwrap());
    }

    #[test]
    fn the_queue_is_bounded() {
        let loader = BoundedLoader::with_capacity(2);
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel();
        let lanes: Vec<Lane> = (0..4).map(|_| Lane::new()).collect();
        loader.submit(lanes[0].next(), move |_| {
            started_tx.send(()).unwrap();
            let _ = gate_rx.recv_timeout(WAIT);
        })
        .unwrap();
        started_rx.recv_timeout(WAIT).unwrap();
        assert!(loader.submit(lanes[1].next(), |_| {}).is_ok());
        assert!(loader.submit(lanes[2].next(), |_| {}).is_ok());
        let refused = loader.submit(lanes[3].next(), |_| {}).unwrap_err();
        assert!(refused.contains("queue is full"), "{refused}");
        gate_tx.send(()).unwrap();
    }

    #[test]
    fn a_panicking_job_does_not_end_the_worker() {
        let loader = BoundedLoader::default();
        loader.submit(Lane::new().next(), |_| panic!("job failure")).unwrap();
        let (tx, rx) = mpsc::channel();
        loader.submit(Lane::new().next(), move |_| tx.send(()).unwrap()).unwrap();
        rx.recv_timeout(WAIT).unwrap();
    }

    #[test]
    fn a_dropped_job_disconnects_its_reply() {
        let loader = BoundedLoader::default();
        let lane = Lane::new();
        let ticket = lane.next();
        lane.cancel();
        let (tx, rx) = mpsc::channel::<()>();
        loader.submit(ticket, move |_| tx.send(()).unwrap()).unwrap();
        assert!(rx.recv_timeout(WAIT).is_err(), "a superseded job never answers (its sender is dropped, not used)");
    }

    #[test]
    fn reads_stop_at_the_limit_and_when_cancelled() {
        let dir = std::env::temp_dir().join(format!("d2r-bounded-loader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.bin");
        std::fs::write(&path, vec![7u8; 200_000]).unwrap();
        let open = || File::open(&path).unwrap();
        assert_eq!(read_limited(open(), 200_000, &|| false).unwrap().len(), 200_000);
        assert_eq!(read_limited(open(), 199_999, &|| false), Err(ReadError::TooLarge(199_999)));
        assert_eq!(read_limited(open(), 200_000, &|| true), Err(ReadError::Cancelled));
        let calls = std::cell::Cell::new(0);
        let after_two = || {
            calls.set(calls.get() + 1);
            calls.get() > 2
        };
        assert_eq!(read_limited(open(), 200_000, &after_two), Err(ReadError::Cancelled));
        assert_eq!(calls.get(), 3, "cancellation is asked before every chunk");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
