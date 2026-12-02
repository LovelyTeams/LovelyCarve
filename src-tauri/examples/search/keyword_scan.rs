//! Headless keyword benchmark that scans every file in a real image using the same data path as
//! `commands/keyword_search.rs`: walk the file tree, stream chunks, and match with `MatcherSet`.
//! Report hits, throughput, and timings by file-size bucket to distinguish filesystem overhead from
//! I/O. The default keyword is `password`. Supply additional keywords as needed, or use
//! `--no-match` to stream without matching.
//! Usage: cargo run --example keyword_scan -- <image> [keyword...] [--no-match] [--threads N] [--chunk-mb N]
//!
//! `--threads N` defaults to one worker. Each worker opens a separate image handle. libvmdk and EWF
//! support positioned reads, while the FairMutex in `ImageSource` serializes reads through a shared
//! handle. Give each thread its own `EvidenceSession` and `FsSession` and share the matcher through
//! an Arc.
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{FsSession, NodeKind};
use lovelycarve_lib::core::filesystem::tree::fs_tree_walk::{walk_image_from, FsWalkEntry};
use lovelycarve_lib::core::filesystem::unalloc::is_virtual_unalloc_id;
use lovelycarve_lib::core::search::keyword::keyword_search::MatcherSet;

/// Bucket files by size. Small files expose per-file filesystem costs such as random reads of
/// inodes or tree blocks. Large files expose underlying I/O bandwidth.
struct Bucket {
    count: usize,
    bytes: u64,
    elapsed: Duration,
    max_file: (u64, String),
}

impl Bucket {
    fn new() -> Self {
        Self {
            count: 0,
            bytes: 0,
            elapsed: Duration::ZERO,
            max_file: (0, String::new()),
        }
    }

    fn merge(&mut self, other: &Bucket) {
        self.count += other.count;
        self.bytes += other.bytes;
        self.elapsed += other.elapsed;
        if other.max_file.0 > self.max_file.0 {
            self.max_file = other.max_file.clone();
        }
    }

    fn report(&self, label: &str) {
        let rate = if self.elapsed.is_zero() {
            0.0
        } else {
            self.bytes as f64 / self.elapsed.as_secs_f64() / 1024.0 / 1024.0
        };
        println!(
            "  {label:<8} {count:>7} files  {bytes:>9.2} MiB  {elapsed:>7.2}s  {rate:>8.0} MiB/s  max {max}",
            count = self.count,
            bytes = self.bytes as f64 / 1048576.0,
            elapsed = self.elapsed.as_secs_f32(),
            max = self.max_file.1
        );
    }
}

fn bucket_of(size: u64) -> usize {
    match size {
        0..=4096 => 0,
        4097..=65536 => 1,
        65537..=1048576 => 2,
        _ => 3,
    }
}

/// Scan counters shared across threads. The single-threaded path also reads them through atomic
/// loads.
struct Counters {
    files: AtomicUsize,
    bytes: AtomicU64,
    total_hits: AtomicUsize,
    read_errors: AtomicUsize,
}

impl Counters {
    fn new() -> Self {
        Self {
            files: AtomicUsize::new(0),
            bytes: AtomicU64::new(0),
            total_hits: AtomicUsize::new(0),
            read_errors: AtomicUsize::new(0),
        }
    }
}

/// Accumulate private worker statistics and merge them when the worker finishes.
struct WorkerStats {
    buckets: Vec<Bucket>,
}

/// Segment size for large files.
const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
/// Split files at or above this size across workers.
const SPLIT_MIN: u64 = 2 * SEGMENT_BYTES;

/// One scan unit is either a whole ordinary file or a 64 MiB segment of a file at least `SPLIT_MIN`
/// bytes long. Stride assignment spreads a large file such as swap across workers so one worker
/// does not hold up the others. Segment workers stream from the beginning and share cached pages,
/// which amortizes the repeated reads.
struct WorkItem {
    entry_idx: usize,
    /// Segment start offset. Zero denotes the whole-file path.
    seg_start: u64,
    /// Segment length, or the file size for the whole-file path.
    seg_len: u64,
}

/// Signal that the segment scan can stop once it reaches `seg_end + carry`. Returning an error from
/// the `stream_file` visitor stops streaming, as `RangeComplete` does in `read_file_range`.
#[derive(Debug)]
struct SegmentDone;

impl std::fmt::Display for SegmentDone {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("segment window scanned")
    }
}

impl std::error::Error for SegmentDone {}

/// Scan the walk-order subset with indexes `start + k * stride`. Each thread owns an
/// `EvidenceSession` with its own libyal handle and an `FsSession`, allowing parallel I/O.
#[allow(clippy::too_many_arguments)]
fn scan_entries(
    image: &Arc<EvidenceSession>,
    entries: &[FsWalkEntry],
    items: &[WorkItem],
    start: usize,
    stride: usize,
    matchers: Option<&MatcherSet>,
    chunk_size: usize,
    counters: &Counters,
    hit_counts: &[AtomicUsize],
) -> anyhow::Result<WorkerStats> {
    let carry_len = matchers
        .map(|m| m.max_pattern_len())
        .unwrap_or(1)
        .saturating_sub(1);
    let mut buckets: Vec<Bucket> = (0..4).map(|_| Bucket::new()).collect();
    // Reuse buffers across chunks. Scan regular files only. Symlinks have no scannable payload
    // here: ext4 stores the target in the inode and marks the entry as `Symlink`.
    let mut scan_buf: Vec<u8> = Vec::with_capacity(chunk_size + carry_len);
    let mut hitbuf: Vec<lovelycarve_lib::core::search::keyword::keyword_search::ByteHit> =
        Vec::new();
    // Use one session for the whole tree. Cache volumes by root instead of reopening the filesystem
    // for every file.
    let mut session = FsSession::new(image);

    let mut pos = start;
    while pos < items.len() {
        let item = &items[pos];
        let entry = &entries[item.entry_idx];
        let whole = item.seg_start == 0 && item.seg_len == entry.node.size;
        if whole || item.seg_start == 0 {
            // Count a segmented file on its first segment only.
            counters.files.fetch_add(1, Ordering::Relaxed);
        }
        let bucket = bucket_of(entry.node.size);
        if entry.node.size > buckets[bucket].max_file.0 {
            buckets[bucket].max_file = (entry.node.size, entry.path.clone());
        }
        let mut carry: Vec<u8> = Vec::with_capacity(carry_len);
        let mut hits = 0usize;
        let file_elapsed = Instant::now();
        if whole {
            match session.stream_file(&entry.node.id, chunk_size, |chunk| {
                if let Some(matchers) = matchers {
                    scan_buf.clear();
                    scan_buf.extend_from_slice(&carry);
                    scan_buf.extend_from_slice(chunk);
                    hitbuf.clear();
                    matchers.scan_chunk(&scan_buf, carry.len(), &mut hitbuf);
                    hits += hitbuf.len();
                    let keep = carry_len.min(chunk.len());
                    carry.clear();
                    carry.extend_from_slice(&chunk[chunk.len() - keep..]);
                }
                Ok(())
            }) {
                Ok(total) => {
                    counters.bytes.fetch_add(total, Ordering::Relaxed);
                    buckets[bucket].bytes += total;
                }
                Err(err) => {
                    counters.read_errors.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("read {} failed: {err:#}", entry.path);
                }
            }
        } else {
            // Stream from the start and skip bytes before the segment. Keep hits whose absolute
            // start lies in `[seg_start, seg_end)`. The previous segment reads through this
            // boundary plus carry and owns hits that start before `seg_start`.
            let seg_end = item.seg_start + item.seg_len;
            let mut base: u64 = 0; // File offset of the next chunk.
            let mut scanned_any = false;
            match session.stream_file(&entry.node.id, chunk_size, |chunk| {
                let chunk_base = base;
                base += chunk.len() as u64;
                if chunk_base + chunk.len() as u64 <= item.seg_start {
                    return Ok(());
                }
                if !scanned_any && chunk_base < item.seg_start {
                    // For the first chunk that contains `seg_start`, keep the prefix as carry but
                    // discard hits that start in it. Those belong to the previous segment.
                    scanned_any = true;
                    let skip = (item.seg_start - chunk_base) as usize;
                    if let Some(matchers) = matchers {
                        scan_buf.clear();
                        scan_buf.extend_from_slice(chunk);
                        hitbuf.clear();
                        matchers.scan_chunk(&scan_buf, skip, &mut hitbuf);
                        hitbuf.retain(|hit| {
                            hit.start >= skip && chunk_base + (hit.start as u64) < seg_end
                        });
                        hits += hitbuf.len();
                        let keep = carry_len.min(chunk.len());
                        carry.clear();
                        carry.extend_from_slice(&chunk[chunk.len() - keep..]);
                    }
                } else {
                    scanned_any = true;
                    if let Some(matchers) = matchers {
                        let window_base = chunk_base - carry.len() as u64;
                        scan_buf.clear();
                        scan_buf.extend_from_slice(&carry);
                        scan_buf.extend_from_slice(chunk);
                        hitbuf.clear();
                        matchers.scan_chunk(&scan_buf, carry.len(), &mut hitbuf);
                        hitbuf.retain(|hit| window_base + (hit.start as u64) < seg_end);
                        hits += hitbuf.len();
                        let keep = carry_len.min(chunk.len());
                        carry.clear();
                        carry.extend_from_slice(&chunk[chunk.len() - keep..]);
                    }
                }
                // Stop after scanning through `seg_end + carry`. The preceding chunk already
                // completed any pattern that could cross the boundary.
                if base >= seg_end + carry_len as u64 {
                    return Err(SegmentDone.into());
                }
                Ok(())
            }) {
                Ok(_total) => {
                    counters.bytes.fetch_add(item.seg_len, Ordering::Relaxed);
                    buckets[bucket].bytes += item.seg_len;
                }
                Err(err) if err.downcast_ref::<SegmentDone>().is_some() => {
                    counters.bytes.fetch_add(item.seg_len, Ordering::Relaxed);
                    buckets[bucket].bytes += item.seg_len;
                }
                Err(err) => {
                    counters.read_errors.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("read {} failed: {err:#}", entry.path);
                }
            }
        }
        let b = &mut buckets[bucket_of(entry.node.size)];
        b.count += 1;
        b.elapsed += file_elapsed.elapsed();
        if hits > 0 {
            counters.total_hits.fetch_add(hits, Ordering::Relaxed);
            // Merge hits by file. All segments share the same slot, so main computes accurate
            // matched_files and most-hits totals across boundaries.
            hit_counts[item.entry_idx].fetch_add(hits, Ordering::Relaxed);
        }
        pos += stride;
    }
    Ok(WorkerStats { buckets })
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "usage: keyword_scan <image> [keyword...] [--no-match] [--threads N] [--chunk-mb N]"
        );
        std::process::exit(2);
    }
    let path = &args[1];
    let no_match = args.iter().any(|arg| arg == "--no-match");
    let mut threads = 1usize;
    let mut chunk_mb = 1usize;
    let mut keywords: Vec<String> = Vec::new();
    let mut it = args.iter().skip(2);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--no-match" => {}
            "--threads" => {
                threads = it
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or_else(|| {
                        eprintln!("bad --threads value");
                        std::process::exit(2)
                    })
                    .max(1);
            }
            "--chunk-mb" => {
                chunk_mb = it
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or_else(|| {
                        eprintln!("bad --chunk-mb value");
                        std::process::exit(2)
                    })
                    .max(1);
            }
            other => keywords.push(other.to_string()),
        }
    }
    let keywords: Vec<String> = if keywords.is_empty() {
        vec!["password".to_string(), "secret".to_string()]
    } else {
        keywords
    };
    let case_sensitive = false;
    let chunk_size = chunk_mb * 1024 * 1024;

    let image = Arc::new(EvidenceSession::open(path)?);
    let info = image.info();
    println!("image:  {}", info.path);
    println!(
        "format: {:?}  size: {} bytes",
        info.source_format, info.size_bytes
    );
    for p in &info.partitions {
        println!(
            "  partition #{} kind={:?} start_lba={} length_lba={}",
            p.id, p.kind, p.start_lba, p.length_lba
        );
    }

    let matchers: Option<Arc<MatcherSet>> = if no_match {
        None
    } else {
        Some(Arc::new(MatcherSet::build(&keywords, case_sensitive)))
    };
    println!(
        "keywords: {keywords:?}  case_sensitive={case_sensitive}  no_match={no_match}  threads={threads}  chunk={chunk_mb}MiB"
    );

    let t0 = Instant::now();
    let entries = Arc::new(walk_image_from(&image, "", usize::MAX)?);
    println!(
        "walk:    {} entries in {:.2}s",
        entries.len(),
        t0.elapsed().as_secs_f32()
    );

    // Scan units in walk order. Keep ordinary files whole and split files at least SPLIT_MIN bytes
    // long into 64 MiB segments, so a large file does not tie up one worker.
    let mut items: Vec<WorkItem> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        if entry.node.kind == NodeKind::File
            && entry.node.size > 0
            && !is_virtual_unalloc_id(&entry.node.id)
        {
            if entry.node.size >= SPLIT_MIN {
                let mut seg_start = 0u64;
                while seg_start < entry.node.size {
                    let seg_len = SEGMENT_BYTES.min(entry.node.size - seg_start);
                    items.push(WorkItem {
                        entry_idx: i,
                        seg_start,
                        seg_len,
                    });
                    seg_start += seg_len;
                }
            } else {
                items.push(WorkItem {
                    entry_idx: i,
                    seg_start: 0,
                    seg_len: entry.node.size,
                });
            }
        }
    }
    println!(
        "items:   {} scan units (split >= {} MiB)",
        items.len(),
        SPLIT_MIN / 1048576
    );

    let counters = Counters::new();
    // Keep one hit slot per file and accumulate every segment in that slot. Compute matched_files
    // and most-hits after the workers finish rather than treating each segment as a file.
    let hit_counts: Vec<AtomicUsize> = (0..entries.len()).map(|_| AtomicUsize::new(0)).collect();
    let done = Arc::new(AtomicBool::new(false));
    let scan_start = Instant::now();
    let image_path = image.path.clone();

    let mut merged = WorkerStats {
        buckets: (0..4).map(|_| Bucket::new()).collect(),
    };
    let merged = std::thread::scope(|scope| -> anyhow::Result<WorkerStats> {
        // The progress thread reads atomic counters every two seconds.
        {
            let done = done.clone();
            let counters = &counters;
            scope.spawn(move || {
                let mut last_report = Instant::now();
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(200));
                    if last_report.elapsed() < Duration::from_secs(2) {
                        continue;
                    }
                    last_report = Instant::now();
                    if done.load(Ordering::Relaxed) {
                        break;
                    }
                    let files = counters.files.load(Ordering::Relaxed);
                    let bytes = counters.bytes.load(Ordering::Relaxed);
                    let read_errors = counters.read_errors.load(Ordering::Relaxed);
                    let rate = bytes as f64 / scan_start.elapsed().as_secs_f64() / 1024.0 / 1024.0;
                    println!(
                        "  {files} files, {:.2} GiB, {rate:.0} MiB/s, {} read errs",
                        bytes as f64 / 1073741824.0,
                        read_errors
                    );
                }
            });
        }

        // Worker zero reuses the main thread's image. Each other worker opens its own handle
        // because libyal handles are not thread-safe and parallel I/O needs independent handles.
        let mut handles = Vec::new();
        for worker in 0..threads {
            let entries = entries.clone();
            let matchers = matchers.clone();
            let counters = &counters;
            let image = image.clone();
            let image_path = image_path.clone();
            let items = &items;
            let hit_counts = &hit_counts;
            handles.push(scope.spawn(move || -> anyhow::Result<WorkerStats> {
                let worker_image = if worker == 0 {
                    image
                } else {
                    Arc::new(EvidenceSession::open(&image_path)?)
                };
                scan_entries(
                    &worker_image,
                    &entries,
                    items,
                    worker,
                    threads,
                    matchers.as_deref(),
                    chunk_size,
                    counters,
                    hit_counts,
                )
            }));
        }
        // Collect every worker result, including panics, and set done before propagating errors.
        // Otherwise, the progress thread keeps running and the scope blocks on join.
        let mut results = Vec::new();
        for handle in handles {
            results.push(
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("scan worker panicked")),
            );
        }
        done.store(true, Ordering::Relaxed);
        for result in results {
            let stats = result??;
            for (merged_bucket, worker_bucket) in merged.buckets.iter_mut().zip(&stats.buckets) {
                merged_bucket.merge(worker_bucket);
            }
        }
        Ok(merged)
    })?;

    let elapsed = scan_start.elapsed();
    let bytes = counters.bytes.load(Ordering::Relaxed);
    let rate = bytes as f64 / elapsed.as_secs_f64() / 1024.0 / 1024.0;
    let matched_files = hit_counts
        .iter()
        .filter(|count| count.load(Ordering::Relaxed) > 0)
        .count();
    let max_hits_file = hit_counts
        .iter()
        .enumerate()
        .map(|(i, count)| (count.load(Ordering::Relaxed), &entries[i]))
        .filter(|(hits, _)| *hits > 0)
        .max_by_key(|(hits, _)| *hits)
        .map(|(hits, entry)| (hits, entry.path.clone()))
        .unwrap_or_default();
    println!();
    println!(
        "scan:    {} files, {:.2} GiB streamed in {:.2}s ({rate:.0} MiB/s)",
        counters.files.load(Ordering::Relaxed),
        bytes as f64 / 1073741824.0,
        elapsed.as_secs_f32()
    );
    println!(
        "  matched files: {matched_files}   total hits: {}",
        counters.total_hits.load(Ordering::Relaxed)
    );
    println!(
        "  read errors:   {}",
        counters.read_errors.load(Ordering::Relaxed)
    );
    println!(
        "  most hits:     {} hits @ {}",
        max_hits_file.0, max_hits_file.1
    );
    println!("  buckets (by size):");
    for (i, label) in ["<=4K", "4K-64K", "64K-1M", ">1M"].iter().enumerate() {
        merged.buckets[i].report(label);
    }
    Ok(())
}
