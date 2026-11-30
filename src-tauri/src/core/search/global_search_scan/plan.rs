//! The work plan: sources cut into work items and claim batches, streamed to
//! the worker pool through a queue.
//!
//! One planner thread reads the index and emits plan chunks while the pool is
//! already scanning: the first files do not wait for a whole volume's rows.
//!
//! - A **plan chunk** ([`PlanChunk`]) is a run of consecutive sources with
//!   their work items. A large source that supports ranged reads is cut into
//!   segments ([`ScanLayout`], 16 MiB by default, only from two segments up)
//!   that spread over the workers, each reading only its own window. A source
//!   that can only be streamed is scanned whole: every segment would stream
//!   from the start of the file, so the bytes read would grow with the square
//!   of the segment count.
//! - **Zero ranges get no segments.** When the filesystem reports the data
//!   ranges of a large source (sparse runs and the uninitialized tail on
//!   NTFS, holes on ext), a keyword-only search plans segments over the data
//!   ranges alone ([`hole_guard`]): zero bytes hold no hit. Every NTFS volume
//!   carries `$BadClus:$Bad`, a stream as long as the volume and almost
//!   entirely sparse; without this the scan reads and matches a volume's
//!   worth of zeroes.
//! - **Batches.** Neighbouring items are claimed together (up to 64 items or
//!   4 MiB). Neighbouring files tend to have neighbouring metadata, and one
//!   worker reading them in a row is what makes its block cache hit. A large
//!   item (a segment, a big file) is a batch of its own.
//! - The **queue** ([`WorkQueue`]) is first in, first out in row order, and a
//!   slow batch never holds back the ones behind it. The planner is not held
//!   back either: it is far faster than the scan, so the number of sources
//!   that progress is measured against is final within the first moments. A
//!   chunk is freed once its batches are done.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex};

use parking_lot::{Condvar, Mutex as QueueMutex};

use crate::core::filesystem::tree::fs_tree::FsSession;
use crate::core::search::global_search::GlobalSearchOptions;
use crate::core::search::keyword::keyword_search::MatcherSet;

use super::window::FileHit;
use super::{ScanLayout, ScanSource};

/// Most neighbouring items, and most bytes, in one batch.
const BATCH_MAX_ITEMS: usize = 64;
const BATCH_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// One unit of scanning: a whole source, or one segment of a large one.
pub(super) struct WorkItem {
    pub source_idx: usize,
    pub segment: Option<Segment>,
}

/// The segment `[start, start + len)` of a large source.
pub(super) struct Segment {
    pub start: u64,
    pub len: u64,
    /// The first segment of its source: the source counts towards progress
    /// when this segment starts.
    pub first: bool,
    pub shared: Arc<SplitSourceState>,
}

/// What the segments of one source share: their hits (context already
/// attached) collect here and the last segment to finish builds the records.
pub(super) struct SplitSourceState {
    pub pending_hits: Mutex<Vec<FileHit>>,
    pub remaining: AtomicUsize,
    pub total_hits: AtomicU64,
}

/// What the planner hands the pool at a time: a run of consecutive sources
/// (in row order), their work items and the claim batches. Source indexes in
/// the items point into this chunk's `sources`.
pub(crate) struct PlanChunk {
    pub sources: Vec<ScanSource>,
    pub(super) items: Vec<WorkItem>,
    /// Half-open ranges `[start, end)` of neighbouring items, each claimed by
    /// one worker.
    pub(super) batches: Vec<(usize, usize)>,
    /// Sources with nothing to scan (empty, or zero ranges only): not read,
    /// but counted as done.
    pub unscanned_sources: u64,
}

impl PlanChunk {
    /// Number of work items (one per segment of a large source).
    #[cfg(test)]
    pub(super) fn item_count(&self) -> usize {
        self.items.len()
    }
}

/// When the zero ranges of a large source (sparse runs, holes, an unwritten
/// tail) need no scanning, the number of bytes to scan in front of each data
/// range; otherwise `None`. Only a keyword-only search qualifies: the encoded
/// bytes of a keyword always include a non-zero byte, so a zero range holds no
/// hit, and a hit that starts inside one touches the data right after it, no
/// more than the longest pattern before the data. A regex has no such bound
/// (`\x00+abc`), so zero ranges are scanned whenever there is one.
pub(crate) fn hole_guard(matchers: &MatcherSet) -> Option<u64> {
    let longest = matchers.max_pattern_len();
    (!matchers.has_regexes() && matchers.zero_windows_never_match(longest))
        .then_some(longest as u64)
}

/// Turn a run of sources (in row order) into work items and claim batches. A
/// large source that supports ranged reads is cut into segments; `session`
/// probes that with a zero-length read. `hole_guard` is the result of
/// [`hole_guard`]: when given, a large source that reports its data ranges
/// gets segments over those ranges only.
pub(crate) fn plan_chunk(
    session: &mut FsSession<'_>,
    sources: Vec<ScanSource>,
    options: &GlobalSearchOptions,
    layout: ScanLayout,
    hole_guard: Option<u64>,
) -> PlanChunk {
    plan_chunk_with(session, sources, options, layout, &mut |session, source| {
        let guard = hole_guard?;
        match session.data_ranges(source.read_id()) {
            Ok(ranges) => ranges.map(|ranges| keep_ranges(&ranges, source.size_bytes, guard)),
            Err(err) => {
                tracing::debug!(
                    "global_search data-range probe failed node={}: {err:#}",
                    source.node_id
                );
                None
            }
        }
    })
}

/// Gives the ranges `(start, len)` to scan in a large source; `None` means the
/// whole source.
pub(super) type RangesOf<'f> =
    &'f mut dyn FnMut(&mut FsSession<'_>, &ScanSource) -> Option<Vec<(u64, u64)>>;

/// [`plan_chunk`] with the ranges to scan in a large source given by
/// `ranges_of`.
pub(super) fn plan_chunk_with(
    session: &mut FsSession<'_>,
    sources: Vec<ScanSource>,
    options: &GlobalSearchOptions,
    layout: ScanLayout,
    ranges_of: RangesOf<'_>,
) -> PlanChunk {
    let segment_bytes = layout.segment_bytes.max(1);
    let mut items = Vec::with_capacity(sources.len());
    let mut unscanned_sources = 0u64;
    for (source_idx, source) in sources.iter().enumerate() {
        if source.size_bytes == 0 {
            unscanned_sources += 1;
            continue;
        }
        let split = !options.stop_after_first
            && source.size_bytes >= segment_bytes.saturating_mul(2)
            && supports_ranged_reads(session, source);
        if !split {
            items.push(WorkItem {
                source_idx,
                segment: None,
            });
            continue;
        }
        let ranges = ranges_of(session, source).unwrap_or_else(|| vec![(0, source.size_bytes)]);
        let segments: Vec<(u64, u64)> = ranges
            .into_iter()
            .flat_map(|(start, len)| {
                let end = start + len;
                (start..end)
                    .step_by(usize::try_from(segment_bytes).unwrap_or(usize::MAX))
                    .map(move |piece| (piece, segment_bytes.min(end - piece)))
            })
            .collect();
        if segments.is_empty() {
            unscanned_sources += 1;
            continue;
        }
        let shared = Arc::new(SplitSourceState {
            pending_hits: Mutex::new(Vec::new()),
            remaining: AtomicUsize::new(segments.len()),
            total_hits: AtomicU64::new(0),
        });
        for (index, (start, len)) in segments.into_iter().enumerate() {
            items.push(WorkItem {
                source_idx,
                segment: Some(Segment {
                    start,
                    len,
                    first: index == 0,
                    shared: Arc::clone(&shared),
                }),
            });
        }
    }
    let batches = batch_ranges(&items, &sources);
    PlanChunk {
        sources,
        items,
        batches,
        unscanned_sources,
    }
}

/// The data ranges (ascending, non-overlapping), each extended `guard` bytes
/// to the front, merged and clipped to the source: a hit can only start
/// inside these.
pub(super) fn keep_ranges(data_ranges: &[(u64, u64)], size: u64, guard: u64) -> Vec<(u64, u64)> {
    let mut keep: Vec<(u64, u64)> = Vec::new();
    for &(start, len) in data_ranges {
        let end = start.saturating_add(len).min(size);
        let start = start.saturating_sub(guard);
        if start >= end {
            continue;
        }
        match keep.last_mut() {
            Some((last_start, last_len)) if *last_start + *last_len >= start => {
                *last_len = end.max(*last_start + *last_len) - *last_start;
            }
            _ => keep.push((start, end - start)),
        }
    }
    keep
}

/// Cut neighbouring items into batches of at most [`BATCH_MAX_ITEMS`] items
/// and [`BATCH_MAX_BYTES`] bytes; an item larger than that is a batch of its
/// own.
pub(super) fn batch_ranges(work: &[WorkItem], sources: &[ScanSource]) -> Vec<(usize, usize)> {
    let mut batches = Vec::new();
    let mut start = 0usize;
    let mut bytes = 0u64;
    for (index, item) in work.iter().enumerate() {
        let len = item
            .segment
            .as_ref()
            .map_or(sources[item.source_idx].size_bytes, |segment| segment.len);
        let full = index > start
            && (index - start >= BATCH_MAX_ITEMS || bytes.saturating_add(len) > BATCH_MAX_BYTES);
        if full {
            batches.push((start, index));
            start = index;
            bytes = 0;
        }
        bytes = bytes.saturating_add(len);
    }
    if start < work.len() {
        batches.push((start, work.len()));
    }
    batches
}

/// Whether the source supports ranged reads, which decides whether a large
/// source is cut into segments. A failed probe counts as "stream only": the
/// whole-source scan then records the read error like any other.
fn supports_ranged_reads(session: &mut FsSession<'_>, source: &ScanSource) -> bool {
    match session.read_range_direct(source.read_id(), 0, 0) {
        Ok(direct) => direct.is_some(),
        Err(err) => {
            tracing::debug!(
                "global_search ranged-read probe failed node={}: {err:#}",
                source.node_id
            );
            false
        }
    }
}

/// Closes a queue when dropped: the workers waiting for a batch wake up
/// however the planner ends, a panic included.
pub(crate) struct CloseOnDrop<'q>(pub &'q WorkQueue);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// A batch waiting to be claimed: its plan chunk and its index there.
pub(super) type QueuedBatch = (Arc<PlanChunk>, usize);

/// The batch queue between the planner and the pool: first in, first out.
pub(crate) struct WorkQueue {
    state: QueueMutex<QueueState>,
    /// A batch can be claimed, or the queue was closed.
    ready: Condvar,
}

#[derive(Default)]
struct QueueState {
    batches: VecDeque<QueuedBatch>,
    closed: bool,
}

impl Default for WorkQueue {
    fn default() -> Self {
        Self {
            state: QueueMutex::new(QueueState::default()),
            ready: Condvar::new(),
        }
    }
}

impl WorkQueue {
    /// Queue every batch of `chunk`, in order.
    pub(crate) fn push(&self, chunk: PlanChunk) {
        let chunk = Arc::new(chunk);
        self.state
            .lock()
            .batches
            .extend((0..chunk.batches.len()).map(|batch| (Arc::clone(&chunk), batch)));
        self.ready.notify_all();
    }

    /// No more batches will come: once the queue is drained, [`Self::next`]
    /// returns `None`.
    pub(crate) fn close(&self) {
        self.state.lock().closed = true;
        self.ready.notify_all();
    }

    /// Claim the next batch, waiting for one if none is queued. `None` once
    /// the queue is closed and drained.
    pub(crate) fn next(&self) -> Option<QueuedBatch> {
        let mut state = self.state.lock();
        loop {
            if let Some(batch) = state.batches.pop_front() {
                return Some(batch);
            }
            if state.closed {
                return None;
            }
            self.ready.wait(&mut state);
        }
    }
}
