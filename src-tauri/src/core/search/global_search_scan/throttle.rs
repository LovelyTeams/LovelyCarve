//! How many workers scan at once.
//!
//! A worker that computes (matching, inflating a compressed image, decrypting)
//! scales with the cores. A worker inside the kernel or waiting for a device
//! does not: past a point more concurrent reads only add waiting. On the
//! machine this was tuned on, a cold 220 GiB image read by 32 workers took a
//! third longer than by 16, with five times the kernel time, and a scan of
//! small files out of the page cache stopped getting faster at about eight
//! workers.
//!
//! The pool therefore starts one worker per logical core and admits only as
//! many as keeps the number of workers that are waiting, not computing, near
//! a target. Every worker has a rank, and a worker claims its next batch only
//! while its rank is below the current limit: it is always the same workers
//! that scan, and the rest sleep between batches, holding no work.
//!
//! The limit follows two measurements: the time the workers spent on their
//! batches, which they report, and the user-mode CPU time the process used
//! meanwhile. What the first exceeds the second by is time the workers
//! waited: for the kernel to copy out of the page cache, for a disk, for a
//! lock, for a core. Where that is the share `s` of their time, `limit × s`
//! workers wait on average, so the limit is `target / s`: the target itself
//! for a scan that only waits on reads, the whole pool for one that only
//! computes (a regex over several encodings, an image whose reads are mostly
//! decompression).
//!
//! The CPU time is that of the whole process. Decoding that a reader hands to
//! other threads counts as the computing it is; so does unrelated work in the
//! same process, which admits more workers than the scan alone would.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use crate::core::platform::cpu_time::process_user_time;

/// Worker time to collect before the limit is reviewed. CPU time is accounted
/// in clock ticks of several milliseconds, so less than about a second of it
/// is too coarse to judge by.
const REVIEW_NANOS: u64 = 1_000_000_000;
/// How often a waiting worker checks whether the scan was stopped.
const STOP_CHECK: Duration = Duration::from_millis(50);

/// Reads the user-mode CPU time of the process; `None` when it is unknown.
type CpuClock = Box<dyn Fn() -> Option<Duration> + Send + Sync>;

/// Admits workers by rank so that about `waiters` of them are waiting rather
/// than computing.
pub(crate) struct Throttle {
    /// Workers ranked below this may claim work. Changed only while `recent`
    /// is locked.
    limit: AtomicUsize,
    /// Workers to keep waiting, which is also the fewest workers admitted.
    waiters: usize,
    workers: usize,
    cpu_clock: CpuClock,
    recent: Mutex<Recent>,
    /// The limit went up.
    raised: Condvar,
}

/// What was measured lately. The two sums are halved at every review, so
/// older batches fade.
#[derive(Default)]
struct Recent {
    /// Time the workers spent on batches.
    busy_nanos: u64,
    /// User-mode CPU time the process used while they did.
    user_nanos: u64,
    /// Batch time reported since the last review.
    unreviewed_nanos: u64,
    /// The CPU clock at the last review.
    clock: Duration,
    /// The scan is over and every worker is admitted for good.
    open: bool,
}

impl Throttle {
    /// A throttle for `workers` workers that aims at `waiters` of them
    /// waiting. It starts at its lowest limit: a scan begins by reading.
    pub(crate) fn new(workers: usize, waiters: usize) -> Self {
        Self::with_cpu_clock(workers, waiters, Box::new(process_user_time))
    }

    /// [`Self::new`] with the CPU clock given. Without CPU time (the clock
    /// reads `None`) waiting cannot be told from computing, and every worker
    /// is admitted.
    pub(super) fn with_cpu_clock(workers: usize, waiters: usize, cpu_clock: CpuClock) -> Self {
        let workers = workers.max(1);
        let waiters = waiters.clamp(1, workers);
        let clock = cpu_clock();
        Self {
            limit: AtomicUsize::new(if clock.is_some() { waiters } else { workers }),
            waiters,
            workers,
            cpu_clock,
            recent: Mutex::new(Recent {
                clock: clock.unwrap_or_default(),
                ..Recent::default()
            }),
            raised: Condvar::new(),
        }
    }

    /// The number of workers admitted at the moment.
    pub(crate) fn limit(&self) -> usize {
        self.limit.load(Ordering::Relaxed)
    }

    /// Wait until the worker ranked `rank` is admitted. Also returns once
    /// `running` reports that the scan was stopped.
    pub(super) fn admit(&self, rank: usize, running: impl Fn() -> bool) {
        if rank < self.limit() {
            return;
        }
        let mut recent = self.recent.lock();
        while rank >= self.limit() && running() {
            self.raised.wait_for(&mut recent, STOP_CHECK);
        }
    }

    /// A worker finished a batch that took it `busy_nanos`.
    pub(super) fn report(&self, busy_nanos: u64) {
        if self.waiters == self.workers {
            return;
        }
        let mut recent = self.recent.lock();
        if recent.open {
            return;
        }
        recent.unreviewed_nanos += busy_nanos;
        if recent.unreviewed_nanos < REVIEW_NANOS {
            return;
        }
        let Some(clock) = (self.cpu_clock)() else {
            return;
        };
        let user = clock.saturating_sub(recent.clock);
        recent.clock = clock;
        recent.busy_nanos = recent.busy_nanos / 2 + recent.unreviewed_nanos;
        recent.user_nanos = recent.user_nanos / 2 + user.as_nanos() as u64;
        recent.unreviewed_nanos = 0;
        let limit = self.limit_for(recent.busy_nanos, recent.user_nanos);
        if limit > self.limit.swap(limit, Ordering::Relaxed) {
            self.raised.notify_all();
        }
    }

    /// The limit that leaves `waiters` workers waiting when the workers
    /// compute for `user_nanos` out of every `busy_nanos`:
    /// `waiters × busy / waited`, rounded to the nearest worker.
    fn limit_for(&self, busy_nanos: u64, user_nanos: u64) -> usize {
        let waited = u128::from(busy_nanos.saturating_sub(user_nanos).max(1));
        let wanted = (self.waiters as u128 * u128::from(busy_nanos) + waited / 2) / waited;
        usize::try_from(wanted)
            .unwrap_or(usize::MAX)
            .clamp(self.waiters, self.workers)
    }

    /// Admit every worker for good. A worker only leaves when the scan is
    /// ending, so the ones still waiting are let through to find that out.
    pub(super) fn open(&self) {
        let mut recent = self.recent.lock();
        recent.open = true;
        self.limit.store(usize::MAX, Ordering::Relaxed);
        self.raised.notify_all();
    }
}

/// Opens a throttle when dropped. Every worker holds one while it runs:
/// however it ends, a panic included, no worker is left waiting for a limit
/// that nobody will raise.
pub(super) struct OpenOnDrop<'t>(pub &'t Throttle);

impl Drop for OpenOnDrop<'_> {
    fn drop(&mut self) {
        self.0.open();
    }
}
