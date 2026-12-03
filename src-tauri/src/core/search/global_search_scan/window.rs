//! Scanning one work item (a whole source, or one segment of a large one)
//! window by window.
//!
//! The scan window is a buffer each worker reuses, laid out as
//! `[carry | newly read]`, and every window is matched once:
//!
//! - **In-place reads.** Where the filesystem has a positioned reader (NTFS,
//!   ext2/3/4, FAT/exFAT, APFS, HFS+, ZFS, contiguous image spans), the source
//!   is opened once and new bytes are read straight into the window behind the
//!   carry: no buffer on the filesystem side and no second copy. Bytes in the
//!   page cache are copied once on their way out of the kernel.
//! - **Streamed reads.** Every other filesystem hands its slabs to a visitor,
//!   which copies them into the same window.
//! - The **window size** ([`super::ScanLayout::chunk_bytes`], 1 MiB by
//!   default) fits the L2 cache, so the bytes just read are matched while
//!   they are still cached instead of being fetched from memory again.
//! - **Carry.** After a window is processed its last bytes move to the front
//!   and the next read lands behind them. The carry holds at least "context
//!   before + longest pattern" bytes ([`scan_carry_len`]), so no hit that
//!   spans two windows is lost and every kept hit has its leading context
//!   inside the window; trailing context that spans windows is completed
//!   from the next one.
//! - **All-zero windows.** A keyword search (and a regex without positional
//!   assertions) cannot hit inside an all-zero window, so such a window skips
//!   the matcher. Runs of zero bytes (sparse files, unwritten ranges,
//!   unallocated space) are the slowest input of a multi-encoding automaton.
//! - **Segments.** The bytes read before a segment only serve as carry
//!   (deduplication and leading context); a hit must start inside the
//!   segment. Reading stops once the carry past the segment end has been read
//!   and every context is complete. The per-file cap keeps the hits with the
//!   lowest offsets.

use std::time::Instant;

use crate::core::filesystem::fs_dispatch::{MissingDataStream, RangeRead};
use crate::core::filesystem::tree::fs_tree::FsSession;
use crate::core::search::keyword::keyword_search::{
    ByteHit, MatchScratch, MatcherSet, SearchEncoding,
};

use super::plan::Segment;
use super::{LocalStats, ScanPool, ScanSource};

/// Bytes of context kept before and after a hit.
pub(super) const CONTEXT_BEFORE: usize = 64;
pub(super) const CONTEXT_AFTER: usize = 128;

/// A hit waiting to become a record: its offset in the file, pattern and
/// encoding, and the context bytes cut out while scanning.
pub(super) struct FileHit {
    pub absolute: u64,
    pub len: usize,
    pub pattern_index: usize,
    pub encoding: SearchEncoding,
    /// The raw context bytes of [`context_span`] (cut short at end of file).
    /// `None` when the scan window did not reach back to the leading context,
    /// which only happens to regex hits longer than the carry; those are read
    /// back when the record is built.
    pub context: Option<Vec<u8>>,
}

/// The item is done (segment window complete, or stop-after-first hit): ends
/// a streamed read early.
#[derive(Debug, thiserror::Error)]
#[error("scan unit complete")]
struct ScanDone;
#[derive(Debug, thiserror::Error)]
#[error("global search cancelled")]
struct CancelMarker;

/// The scan buffers and stage timers one worker reuses.
#[derive(Default)]
pub(super) struct ScanScratch {
    /// The scan window `[carry | newly read]`. It only ever grows; the scan
    /// loop tracks how much of it is in use.
    window: Vec<u8>,
    hits_buf: Vec<ByteHit>,
    matcher: MatchScratch,
    pub stats: LocalStats,
}

/// The state of one item's scan.
#[derive(Default)]
pub(super) struct ItemScan {
    pub stored: Vec<FileHit>,
    /// Hits whose trailing context is still incomplete: index into `stored`
    /// and the file offset where the context ends.
    pending: Vec<(usize, u64)>,
    pub hit_count: u64,
    /// Stop-after-first has triggered: only contexts are completed, nothing
    /// more is matched.
    stop_requested: bool,
    pub read_error: bool,
    pub cancelled: bool,
}

impl ItemScan {
    /// Store a hit with the context the current window holds; if the context
    /// runs past the end of the window it is registered for completion.
    fn store(&mut self, hit: &ByteHit, absolute: u64, window: &[u8], window_start: u64) {
        let (context_start, context_end) = context_span(absolute, hit.len);
        let window_end = window_start + window.len() as u64;
        // The matcher only reports ranges inside the window; `get` guards the
        // slicing, so an unexpected range falls back to the read-back instead
        // of panicking.
        let context = if context_start >= window_start {
            let from = (context_start - window_start) as usize;
            let to = (context_end.min(window_end) - window_start) as usize;
            window.get(from..to).map(<[u8]>::to_vec)
        } else {
            None
        };
        if context.is_some() && context_end > window_end {
            self.pending.push((self.stored.len(), context_end));
        }
        self.stored.push(FileHit {
            absolute,
            len: hit.len,
            pattern_index: hit.keyword_index,
            encoding: hit.encoding,
            context,
        });
    }

    /// Complete pending trailing contexts from a new window. The window
    /// starts before the end of the previous one (the carry), so the end of
    /// the bytes already taken always lies inside it.
    fn complete_pending(&mut self, window: &[u8], window_start: u64) {
        if self.pending.is_empty() {
            return;
        }
        let window_end = window_start + window.len() as u64;
        let stored = &mut self.stored;
        self.pending.retain(|&(index, context_end)| {
            let Some(hit) = stored.get_mut(index) else {
                return false;
            };
            let (context_start, _) = context_span(hit.absolute, hit.len);
            let Some(context) = hit.context.as_mut() else {
                return false;
            };
            let have_end = context_start + context.len() as u64;
            if have_end >= window_start && have_end < window_end {
                let from = (have_end - window_start) as usize;
                let to = (context_end.min(window_end) - window_start) as usize;
                if let Some(bytes) = window.get(from..to) {
                    context.extend_from_slice(bytes);
                }
            }
            context_start + (context.len() as u64) < context_end
        });
    }
}

/// The file range `[start, end)` of a hit's context: [`CONTEXT_BEFORE`] bytes
/// before the hit (fewer at the start of the file) and
/// `len + CONTEXT_BEFORE + CONTEXT_AFTER` bytes in total (the reader cuts it
/// short at end of file).
pub(super) fn context_span(absolute: u64, len: usize) -> (u64, u64) {
    let start = absolute.saturating_sub(CONTEXT_BEFORE as u64);
    (start, start + (len + CONTEXT_BEFORE + CONTEXT_AFTER) as u64)
}

/// The carry of the scan window: the matcher's own carry (no hit across two
/// windows is lost) and at least "context before + longest pattern". A hit
/// that lies wholly inside the carry was reported by the previous window and
/// is dropped, so a kept hit starts at least [`CONTEXT_BEFORE`] bytes into
/// the window and its leading context is inside it.
pub(super) fn scan_carry_len(matchers: &MatcherSet) -> usize {
    matchers
        .carry_len()
        .max(CONTEXT_BEFORE + matchers.max_pattern_len())
}

/// Whether every byte of the window is zero. A window with other bytes
/// returns at its first non-zero byte.
fn is_all_zero(bytes: &[u8]) -> bool {
    let (blocks, tail) = bytes.as_chunks::<32>();
    blocks.iter().all(|block| *block == [0u8; 32]) && tail.iter().all(|byte| *byte == 0)
}

/// What to do after a window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    /// The item is done: the segment window is complete, or stop-after-first
    /// has its hit and the context is whole.
    Done,
}

/// Processes the windows of one item: matches, keeps the hits that start in
/// the item's range and cuts out their contexts.
struct WindowScanner<'p, 'a> {
    pool: &'p ScanPool<'a>,
    scan: ItemScan,
    /// A hit must start inside `[keep_start, keep_end)`.
    keep_start: u64,
    keep_end: u64,
    /// Reading may stop here once every context is complete: a hit that
    /// crosses the end of the segment belongs to it, and the carry past the
    /// end is enough to see such a hit whole.
    stop_at: u64,
    carry_limit: usize,
    per_file_cap: usize,
    stop_after_first: bool,
}

impl WindowScanner<'_, '_> {
    /// Process `window = [carry | newly read]`, which starts at file offset
    /// `window_start`.
    fn process(
        &mut self,
        window: &[u8],
        carry_len: usize,
        window_start: u64,
        hits_buf: &mut Vec<ByteHit>,
        matcher: &mut MatchScratch,
        stats: &mut LocalStats,
    ) -> Flow {
        let pool = self.pool;
        let scan = &mut self.scan;
        scan.complete_pending(window, window_start);
        if !scan.stop_requested {
            let match_started = Instant::now();
            if window.len() <= pool.zero_skip_len && is_all_zero(window) {
                stats.zero_bytes += (window.len() - carry_len) as u64;
            } else {
                hits_buf.clear();
                pool.matchers
                    .scan_chunk_with(window, carry_len, hits_buf, matcher);
                // A stable sort: the per-file cap keeps the hits that come
                // first in the file, and hits at one offset stay in the
                // matcher's order.
                hits_buf.sort_by_key(|hit| hit.start);
                for hit in hits_buf.iter() {
                    let absolute = window_start + hit.start as u64;
                    if absolute < self.keep_start || absolute >= self.keep_end {
                        continue;
                    }
                    scan.hit_count += 1;
                    if scan.stored.len() < self.per_file_cap {
                        scan.store(hit, absolute, window, window_start);
                    }
                    if self.stop_after_first {
                        scan.stop_requested = true;
                        break;
                    }
                }
            }
            stats.match_nanos += match_started.elapsed().as_nanos() as u64;
        }
        let next_offset = window_start + window.len() as u64;
        if scan.pending.is_empty() && (scan.stop_requested || next_offset >= self.stop_at) {
            Flow::Done
        } else {
            Flow::Continue
        }
    }
}

/// Scan one work item (a whole source or a segment). A segment starts reading
/// one carry before its own start.
pub(super) fn scan_item(
    session: &mut FsSession<'_>,
    scratch: &mut ScanScratch,
    pool: &ScanPool<'_>,
    source: &ScanSource,
    segment: Option<&Segment>,
) -> ItemScan {
    let carry_limit = scan_carry_len(pool.matchers);
    let (keep_start, keep_end, read_start) = match segment {
        Some(segment) => (
            segment.start,
            segment.start + segment.len,
            segment.start.saturating_sub(carry_limit as u64),
        ),
        None => (0, u64::MAX, 0),
    };
    let mut scanner = WindowScanner {
        pool,
        scan: ItemScan::default(),
        keep_start,
        keep_end,
        stop_at: keep_end.saturating_add(carry_limit as u64),
        carry_limit,
        per_file_cap: pool.options.per_file_cap.max(1) as usize,
        stop_after_first: pool.options.stop_after_first,
    };
    let pulled = session.with_range_reader(source.read_id(), |read_at| {
        pull_scan(read_at, &mut scanner, scratch, read_start)
    });
    let result = match pulled {
        Ok(Some(result)) => result,
        Ok(None) => {
            let reach = match segment {
                Some(_) => StreamReach::FromOffset(read_start),
                None => StreamReach::WholeSource,
            };
            push_scan(session, &mut scanner, scratch, source, reach)
        }
        Err(err) => Err(err),
    };
    let mut scan = scanner.scan;
    match result {
        Ok(()) => {}
        Err(err) if err.downcast_ref::<CancelMarker>().is_some() => scan.cancelled = true,
        // Nothing to search, and nothing failed to read: the file has no data
        // stream on the image (NTFS metadata, a record caught mid-update).
        Err(err) if err.downcast_ref::<MissingDataStream>().is_some() => {
            tracing::debug!(
                "global_search no data stream node={}: {err:#}",
                source.node_id
            );
        }
        Err(err) => {
            scan.read_error = true;
            tracing::warn!("global_search stream err node={}: {err:#}", source.node_id);
        }
    }
    scan
}

/// In-place reads: read window after window from `read_start` straight into
/// the scan window and process each, until the item is done or the file ends.
fn pull_scan(
    read_at: RangeRead<'_>,
    scanner: &mut WindowScanner<'_, '_>,
    scratch: &mut ScanScratch,
    read_start: u64,
) -> anyhow::Result<()> {
    let pool = scanner.pool;
    let ScanScratch {
        window,
        hits_buf,
        matcher,
        stats,
    } = scratch;
    let chunk = pool.layout.chunk_bytes.max(1);
    // Past the end of a segment, read only as far as the hits and their
    // trailing contexts need, not another whole window.
    let read_limit = scanner.stop_at.saturating_add(CONTEXT_AFTER as u64);
    let mut carry_len = 0usize;
    let mut position = read_start;
    loop {
        if pool.cancel_flag.is_cancelled() {
            return Err(CancelMarker.into());
        }
        let want = match usize::try_from(read_limit.saturating_sub(position)) {
            Ok(left) if left > 0 => chunk.min(left),
            _ => chunk,
        };
        if window.len() < carry_len + want {
            window.resize(carry_len + want, 0);
        }
        let read_started = Instant::now();
        let read = read_at(position, &mut window[carry_len..carry_len + want])?;
        stats.read_nanos += read_started.elapsed().as_nanos() as u64;
        stats.bytes += read as u64;
        if read == 0 {
            return Ok(());
        }
        let filled = carry_len + read;
        let flow = scanner.process(
            &window[..filled],
            carry_len,
            position - carry_len as u64,
            hits_buf,
            matcher,
            stats,
        );
        position += read as u64;
        // A reader returns fewer bytes than asked for only at end of file.
        if flow == Flow::Done || read < want {
            return Ok(());
        }
        carry_len = scanner.carry_limit.min(filled);
        window.copy_within(filled - carry_len..filled, 0);
    }
}

/// Where a streamed read starts.
#[derive(Clone, Copy)]
enum StreamReach {
    /// The source from its first byte.
    WholeSource,
    /// A segment of a source that supports ranged reads: from this offset on.
    FromOffset(u64),
}

/// Streamed reads: the filesystem hands its slabs to a visitor that copies
/// them into the scan window and processes it. A segment of a large source
/// that supports ranged reads goes through [`FsSession::stream_file_range`]
/// and reads its own window only; everything else streams from the start of
/// the file.
fn push_scan(
    session: &mut FsSession<'_>,
    scanner: &mut WindowScanner<'_, '_>,
    scratch: &mut ScanScratch,
    source: &ScanSource,
    reach: StreamReach,
) -> anyhow::Result<()> {
    let pool = scanner.pool;
    let ScanScratch {
        window,
        hits_buf,
        matcher,
        stats,
    } = scratch;
    let chunk = pool.layout.chunk_bytes.max(1);
    let mut carry_len = 0usize;
    let mut next_offset = match reach {
        StreamReach::WholeSource => 0,
        StreamReach::FromOffset(offset) => offset,
    };
    let mut visitor_nanos = 0u64;
    let stream_started = Instant::now();
    let visitor = |slab: &[u8]| -> anyhow::Result<()> {
        if pool.cancel_flag.is_cancelled() {
            return Err(CancelMarker.into());
        }
        let visit_started = Instant::now();
        let filled = carry_len + slab.len();
        if window.len() < filled {
            window.resize(filled, 0);
        }
        window[carry_len..filled].copy_from_slice(slab);
        stats.copy_nanos += visit_started.elapsed().as_nanos() as u64;
        stats.bytes += slab.len() as u64;
        let flow = scanner.process(
            &window[..filled],
            carry_len,
            next_offset - carry_len as u64,
            hits_buf,
            matcher,
            stats,
        );
        next_offset += slab.len() as u64;
        if flow == Flow::Continue {
            carry_len = scanner.carry_limit.min(filled);
            window.copy_within(filled - carry_len..filled, 0);
        }
        visitor_nanos += visit_started.elapsed().as_nanos() as u64;
        match flow {
            Flow::Continue => Ok(()),
            Flow::Done => Err(ScanDone.into()),
        }
    };
    let result = match reach {
        StreamReach::FromOffset(offset) => {
            session.stream_file_range(source.read_id(), offset, u64::MAX, chunk, visitor)
        }
        StreamReach::WholeSource => {
            // The stream buffer need not be larger than the source: nearly
            // every file is small, and the filesystem sizes its buffer by
            // this.
            let slab = usize::try_from(source.size_bytes)
                .unwrap_or(usize::MAX)
                .saturating_add(1)
                .min(chunk);
            session.stream_file(source.read_id(), slab, visitor)
        }
    };
    stats.read_nanos += (stream_started.elapsed().as_nanos() as u64).saturating_sub(visitor_nanos);
    match result {
        Ok(_) => Ok(()),
        Err(err) if err.downcast_ref::<ScanDone>().is_some() => Ok(()),
        Err(err) => Err(err),
    }
}
