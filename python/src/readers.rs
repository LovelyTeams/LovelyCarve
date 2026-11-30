//! The reader threads of one image.
//!
//! A filesystem session keeps the volumes it has opened, but its handles
//! cannot move between threads. Each reader thread therefore owns one
//! session for the life of the image, and a call runs on whichever thread is
//! idle: repeated listings and reads reuse the opened volumes, and calls from
//! several Python threads run side by side.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    thread::JoinHandle,
};

use anyhow::anyhow;
use lovelycarve_lib::core::filesystem::{
    evidence_session::EvidenceSession, tree::fs_tree::FsSession,
};

use crate::errors::Closed;

type Task = Box<dyn for<'session> FnOnce(&mut FsSession<'session>) + Send>;

/// Most reader threads one image starts.
const MAX_THREADS: usize = 8;

pub(crate) struct Readers {
    session: Arc<EvidenceSession>,
    queue: Mutex<Option<mpsc::Sender<Task>>>,
    tasks: Arc<Mutex<mpsc::Receiver<Task>>>,
    /// The started threads; `None` once the readers are shut down.
    threads: Mutex<Option<Vec<JoinHandle<()>>>>,
    idle: Arc<AtomicUsize>,
    limit: usize,
}

impl Readers {
    pub(crate) fn new(session: Arc<EvidenceSession>) -> Self {
        let (queue, tasks) = mpsc::channel();
        let limit = std::thread::available_parallelism()
            .map_or(4, |threads| threads.get().clamp(2, MAX_THREADS));
        Self {
            session,
            queue: Mutex::new(Some(queue)),
            tasks: Arc::new(Mutex::new(tasks)),
            threads: Mutex::new(Some(Vec::new())),
            idle: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    /// Run `task` with a reader thread's session and wait for its result.
    pub(crate) fn run<T, F>(&self, task: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: for<'session> FnOnce(&mut FsSession<'session>) -> anyhow::Result<T> + Send + 'static,
    {
        let queue = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or(Closed)?;
        self.start_thread_if_busy()?;
        let (reply, result) = mpsc::sync_channel(1);
        let task: Task = Box::new(move |session| {
            // The caller waits for the reply; it is gone only when its own
            // thread ended, and then nobody needs the result.
            if reply.send(task(session)).is_err() {
                tracing::debug!("reader call abandoned by its caller");
            }
        });
        queue.send(task).map_err(|_| Closed)?;
        drop(queue);
        result
            .recv()
            .map_err(|_| anyhow!("a reader thread stopped while serving the call"))?
    }

    fn start_thread_if_busy(&self) -> anyhow::Result<()> {
        if self.idle.load(Ordering::Acquire) > 0 {
            return Ok(());
        }
        let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(threads) = threads.as_mut() else {
            return Err(Closed.into());
        };
        threads.retain(|thread| !thread.is_finished());
        if threads.len() >= self.limit {
            return Ok(());
        }
        let session = Arc::clone(&self.session);
        let tasks = Arc::clone(&self.tasks);
        let idle = Arc::clone(&self.idle);
        let thread = std::thread::Builder::new()
            .name(format!("lovelycarve-reader-{}", threads.len()))
            .spawn(move || serve(session, tasks, idle))?;
        threads.push(thread);
        Ok(())
    }

    /// Stop taking calls and wait until every thread has served the calls
    /// already queued and released its session.
    pub(crate) fn shut_down(&self) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let threads = self
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        for thread in threads {
            // A panic inside a task is caught in `serve`; a thread that
            // panicked outside one has already released its session.
            if thread.join().is_err() {
                tracing::warn!("reader thread panicked");
            }
        }
    }
}

fn serve(
    session: Arc<EvidenceSession>,
    tasks: Arc<Mutex<mpsc::Receiver<Task>>>,
    idle: Arc<AtomicUsize>,
) {
    let mut volumes = FsSession::new(&session);
    loop {
        idle.fetch_add(1, Ordering::AcqRel);
        let task = tasks.lock().unwrap_or_else(PoisonError::into_inner).recv();
        idle.fetch_sub(1, Ordering::AcqRel);
        let Ok(task) = task else {
            return;
        };
        // A task that panics leaves its session in an unknown state: drop
        // the opened volumes. Its caller sees the reply channel close.
        if catch_unwind(AssertUnwindSafe(|| task(&mut volumes))).is_err() {
            volumes = FsSession::new(&session);
        }
    }
}
