//! The scan worker pool of the global search (the worker side of
//! [`crate::core::search::global_search`]).
//!
//! A planner thread streams batches of work items into a queue ([`plan`]).
//! Each worker keeps one [`FsSession`] (volumes cached per root) and one
//! reusable scan window, claims batches in row order, reads and matches them
//! window by window ([`window`]), cuts the hit contexts out of the window it
//! is scanning, and hands finished hit records to the drain thread, which
//! numbers and stores them.
//!
//! - **One worker per logical core, not all of them scanning.** Computing
//!   scales with the cores: matching (several keywords in several encodings,
//!   a regex) and reads that are mostly decompression. Waiting on the kernel
//!   or a device does not, past a handful of concurrent readers. The
//!   [`Throttle`] admits as many workers as keeps the number of them that
//!   wait near a target: about a dozen when the scan mostly reads, all of
//!   them when it mostly computes.
//! - **The per-file cap follows file order.** The hits of a window are sorted
//!   by offset before they count towards the cap; each segment of a large
//!   source keeps its first N, and the last segment to finish merges them by
//!   offset and cuts again. Whole-source and segmented scans therefore pick
//!   the same hits, whatever the scheduling.
//! - A read error is recorded per source and is not fatal. A file without a
//!   data stream ([`MissingDataStream`]) scans as an empty file, not as a
//!   read error.
//!
//! [`MissingDataStream`]: crate::core::filesystem::fs_dispatch::MissingDataStream

mod plan;
mod records;
mod throttle;
mod window;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::FsSession;
use crate::core::search::global_search::GlobalSearchOptions;
use crate::core::search::global_search_store::GlobalSearchHit;
use crate::core::search::keyword::keyword_search::MatcherSet;

pub(crate) use plan::{hole_guard, plan_chunk, CloseOnDrop, PlanChunk, WorkQueue};
use plan::{QueuedBatch, Segment, WorkItem};
use records::build_records;
pub(crate) use records::preview_of;
use throttle::OpenOnDrop;
pub(crate) use throttle::Throttle;
use window::{scan_carry_len, scan_item, FileHit, ScanScratch};

/// Workers the scan aims to have waiting on reads rather than computing,
/// unless the caller says otherwise; see [`Throttle`]. On the machine this
/// was measured on, a cold 220 GiB image took 55 s with 8 workers, 52 s with
/// 12 (about ten of them waiting at any time), 57 s with 16 and 77 s with 32.
pub(crate) const WAITING_WORKERS: usize = 10;

/// Sizes of the scan window and of the segments of a large source. The
/// production values are [`ScanLayout::default`]; tests use small ones to
/// cover window boundaries and the segment paths.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScanLayout {
    /// Bytes read into the scan window at a time (the carry comes on top,
    /// see [`window`]).
    pub chunk_bytes: usize,
    /// Segment length of a large source. A source that supports ranged reads
    /// is cut once it is at least two segments long.
    pub segment_bytes: u64,
}

impl Default for ScanLayout {
    fn default() -> Self {
        Self {
            // Fits the L2 cache: the window is matched while the bytes just
            // read are still cached. Page-cache reads measured a quarter
            // faster with windows of 256 KiB to 1 MiB than with 4 MiB.
            chunk_bytes: 1024 * 1024,
            segment_bytes: 16 * 1024 * 1024,
        }
    }
}

/// One thing to scan: a file, or an `unalloc:` / `diskgap:` virtual node.
#[derive(Debug, Clone)]
pub(crate) struct ScanSource {
    /// The node id that is reported and stored.
    pub node_id: String,
    /// The node id that is read (the backing filesystem node of a host Docker
    /// file); `None` when it is `node_id`.
    pub read_id: Option<String>,
    pub name: String,
    pub size_bytes: u64,
    /// The path shown: the relative path of a file, the name of a virtual
    /// node.
    pub path: String,
    pub volume_key: String,
    /// `file`, `unallocated` or `diskgap`.
    pub source_kind: &'static str,
}

impl ScanSource {
    pub(crate) fn read_id(&self) -> &str {
        self.read_id.as_deref().unwrap_or(&self.node_id)
    }
}

/// What one worker found in one work item. A segment that is not the last of
/// its source carries no records. Only items with hits or a read error are
/// sent to the drain thread.
pub(crate) struct SourceOutcome {
    /// The plan chunk the source belongs to, and its index there.
    pub chunk: Arc<PlanChunk>,
    pub source_idx: usize,
    pub records: Vec<GlobalSearchHit>,
    pub hit_count: u64,
    pub read_error: bool,
}

/// What the pool shares: its inputs, the batch queue and the progress
/// counters the drain thread reports from.
pub(crate) struct ScanPool<'a> {
    pub queue: &'a WorkQueue,
    pub matchers: &'a MatcherSet,
    pub options: &'a GlobalSearchOptions,
    /// Keywords first, then regexes, numbered as in the `MatcherSet`.
    pub patterns: &'a [String],
    pub keyword_count: usize,
    pub cancel_flag: &'a CancellationToken,
    /// Set when the global cap is reached or a worker could not start:
    /// workers claim no further items.
    pub stop_flag: &'a AtomicBool,
    pub layout: ScanLayout,
    /// An all-zero window of at most this many bytes is not matched; 0 means
    /// every window is (see [`zero_skip_len`]).
    pub zero_skip_len: usize,
    /// Decides how many of the workers scan at a time.
    pub throttle: Throttle,
    /// Sources planned so far; final once the planner is done.
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    pub files_scanned: AtomicU64,
    pub stats: ScanStats,
}

impl ScanPool<'_> {
    /// Whether workers and the planner should carry on.
    pub(crate) fn keep_going(&self) -> bool {
        !self.cancel_flag.is_cancelled() && !self.stop_flag.load(Ordering::Relaxed)
    }

    /// Wait until the worker ranked `rank` is admitted, then claim the next
    /// batch. `None` when there is nothing more for it to scan: the queue is
    /// closed and drained, or the scan was stopped.
    fn claim(&self, rank: usize) -> Option<QueuedBatch> {
        self.throttle.admit(rank, || self.keep_going());
        if self.keep_going() {
            self.queue.next()
        } else {
            None
        }
    }
}

/// The longest window that may skip matching when it is all zeroes: that
/// length if the patterns have no hit in an all-zero window this long, else 0
/// (never skip).
pub(crate) fn zero_skip_len(matchers: &MatcherSet, layout: ScanLayout) -> usize {
    let window = layout.chunk_bytes.max(1) + scan_carry_len(matchers);
    if matchers.zero_windows_never_match(window) {
        window
    } else {
        0
    }
}

/// Time spent per stage (nanoseconds, summed over all workers) and byte
/// counts, logged when the scan ends.
#[derive(Default)]
pub(crate) struct ScanStats {
    /// Scanning batches, every stage included. Divided by the duration of
    /// the scan it is the number of workers that were scanning on average.
    pub busy_nanos: AtomicU64,
    /// Reading file contents, including the copy out of the page cache.
    pub read_nanos: AtomicU64,
    /// Copying streamed slabs into the scan window.
    pub copy_nanos: AtomicU64,
    pub match_nanos: AtomicU64,
    /// Building hit records (decoding and trimming contexts).
    pub record_nanos: AtomicU64,
    pub bytes: AtomicU64,
    /// Bytes that were all zero and skipped the matcher.
    pub zero_bytes: AtomicU64,
}

/// The stage counters of one worker, added to [`ScanStats`] once per batch:
/// adding to the shared atomics on every read would have every worker fight
/// over one cache line.
#[derive(Default)]
pub(crate) struct LocalStats {
    busy_nanos: u64,
    pub read_nanos: u64,
    pub copy_nanos: u64,
    pub match_nanos: u64,
    pub record_nanos: u64,
    pub bytes: u64,
    pub zero_bytes: u64,
    files: u64,
}

impl LocalStats {
    fn flush(&mut self, pool: &ScanPool<'_>) {
        let stats = std::mem::take(self);
        let shared = &pool.stats;
        for (counter, value) in [
            (&shared.busy_nanos, stats.busy_nanos),
            (&shared.read_nanos, stats.read_nanos),
            (&shared.copy_nanos, stats.copy_nanos),
            (&shared.match_nanos, stats.match_nanos),
            (&shared.record_nanos, stats.record_nanos),
            (&shared.bytes, stats.bytes),
            (&shared.zero_bytes, stats.zero_bytes),
            (&pool.files_done, stats.files),
            (&pool.files_scanned, stats.files),
        ] {
            counter.fetch_add(value, Ordering::Relaxed);
        }
    }
}

/// Lock recovery after a worker panic: one panic must not fail the search.
fn recover_poison<T>(result: std::sync::LockResult<T>) -> T {
    result.unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The life of the worker ranked `rank`: wait to be admitted, then claim
/// batches and scan them until the queue is drained or the scan is stopped.
/// A whole source yields its records at once, a segmented one when its last
/// segment finishes.
///
/// `open_image` gives the image handle the worker reads through. It is called
/// once the worker has its first batch: a small scope, or a scan that mostly
/// reads, leaves much of the pool without work, and reopening a container
/// image is not free. Its error is the only one returned.
pub(crate) fn scan_worker(
    pool: &ScanPool<'_>,
    rank: usize,
    open_image: impl FnOnce() -> anyhow::Result<Arc<EvidenceSession>>,
    tx: &SyncSender<SourceOutcome>,
) -> anyhow::Result<()> {
    let _release = OpenOnDrop(&pool.throttle);
    let mut next = pool.claim(rank);
    if next.is_none() {
        return Ok(());
    }
    let image = open_image()?;
    let mut session = FsSession::new(&image);
    let mut scratch = ScanScratch::default();
    while let Some((chunk, batch)) = next {
        let started = Instant::now();
        let (start, end) = chunk.batches[batch];
        let keep_going = chunk.items[start..end]
            .iter()
            .all(|item| scan_work_item(pool, &mut session, &mut scratch, &chunk, item, tx));
        let stats = &mut scratch.stats;
        stats.busy_nanos = started.elapsed().as_nanos() as u64;
        pool.throttle.report(stats.busy_nanos);
        stats.flush(pool);
        if !keep_going {
            break;
        }
        next = pool.claim(rank);
    }
    Ok(())
}

/// Scan one work item and hand anything worth reporting to the drain thread.
/// `false` means the worker should stop (cancelled, global cap reached, or
/// the drain thread is gone).
fn scan_work_item(
    pool: &ScanPool<'_>,
    session: &mut FsSession<'_>,
    scratch: &mut ScanScratch,
    chunk: &Arc<PlanChunk>,
    item: &WorkItem,
    tx: &SyncSender<SourceOutcome>,
) -> bool {
    if !pool.keep_going() {
        return false;
    }
    let source = &chunk.sources[item.source_idx];
    if item.segment.as_ref().is_none_or(|segment| segment.first) {
        scratch.stats.files += 1;
    }
    let scan = scan_item(session, scratch, pool, source, item.segment.as_ref());
    let has_hits = scan.hit_count > 0;
    let record_started = has_hits.then(Instant::now);
    let records = match &item.segment {
        None => build_records(session, pool, source, scan.stored, scan.hit_count),
        Some(segment) => {
            finish_segment(session, pool, source, segment, scan.stored, scan.hit_count)
        }
    };
    if let Some(started) = record_started {
        scratch.stats.record_nanos += started.elapsed().as_nanos() as u64;
    }
    // An item without hits or a read error (nearly all of a whole-volume
    // scan) does not bother the drain thread: progress travels through the
    // atomic counters, and there is nothing else to report.
    if has_hits || !records.is_empty() || scan.read_error {
        let outcome = SourceOutcome {
            chunk: Arc::clone(chunk),
            source_idx: item.source_idx,
            records,
            hit_count: scan.hit_count,
            read_error: scan.read_error,
        };
        if tx.send(outcome).is_err() {
            return false;
        }
    }
    !scan.cancelled
}

/// One segment of a segmented source is done: its hits join the shared state.
/// The last segment to finish merges all of them by offset, cuts to the
/// per-file cap and builds every record; the hit count is the sum over the
/// segments.
fn finish_segment(
    session: &mut FsSession<'_>,
    pool: &ScanPool<'_>,
    source: &ScanSource,
    segment: &Segment,
    mut stored: Vec<FileHit>,
    hit_count: u64,
) -> Vec<GlobalSearchHit> {
    let per_file_cap = pool.options.per_file_cap.max(1) as usize;
    let shared = &segment.shared;
    shared.total_hits.fetch_add(hit_count, Ordering::SeqCst);
    {
        let mut pending = recover_poison(shared.pending_hits.lock());
        pending.append(&mut stored);
        // A source can have many segments. Once a few caps' worth of hits has
        // collected, merge early and keep only the earliest: a hit that makes
        // the final cut is among the first N of its own segment, so cutting
        // here never drops it.
        if pending.len() > per_file_cap.saturating_mul(4) {
            keep_earliest(&mut pending, per_file_cap);
        }
    }
    if shared.remaining.fetch_sub(1, Ordering::SeqCst) != 1 {
        return Vec::new();
    }
    let total = shared.total_hits.load(Ordering::SeqCst);
    let mut hits = std::mem::take(&mut *recover_poison(shared.pending_hits.lock()));
    keep_earliest(&mut hits, per_file_cap);
    build_records(session, pool, source, hits, total)
}

/// Keep the `cap` hits with the lowest offsets. Segments do not overlap, so a
/// stable sort leaves hits at one offset in the order their segment found
/// them.
fn keep_earliest(hits: &mut Vec<FileHit>, cap: usize) {
    hits.sort_by_key(|hit| hit.absolute);
    hits.truncate(cap);
}

#[cfg(test)]
#[path = "global_search_scan_tests.rs"]
mod tests;
