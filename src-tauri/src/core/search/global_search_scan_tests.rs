use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::plan::{batch_ranges, keep_ranges, plan_chunk_with};
use super::records::{
    collapse_newlines, context_full, CONTEXT_FULL_CHARS, CONTEXT_FULL_LINES, CONTEXT_PREVIEW_CHARS,
};
use super::window::context_span;
use super::*;
use crate::core::evidence::image::PartitionKind;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::fs_dispatch::MissingDataStream;
use crate::core::search::global_search::GlobalSearchScope;
use crate::core::search::keyword::keyword_search::SearchEncoding;

/// Pseudo-random printable text with keywords planted in it (across window
/// and segment boundaries and at the end of the file).
fn planted_bytes(len: usize, plants: &[(usize, &[u8])]) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    let mut data: Vec<u8> = (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let byte = b' ' + (state % 95) as u8;
            // A line break now and then, to cover how contexts fold them.
            if state % 61 == 0 {
                b'\n'
            } else {
                byte
            }
        })
        .collect();
    for (offset, bytes) in plants {
        data[*offset..*offset + bytes.len()].copy_from_slice(bytes);
    }
    data
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn utf16be(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

fn options(per_file_cap: u32, stop_after_first: bool) -> GlobalSearchOptions {
    GlobalSearchOptions {
        keys: vec!["password".to_string()],
        regexes: Vec::new(),
        codepages: Vec::new(),
        match_case: false,
        search_deleted: true,
        search_empty_space: false,
        calc_hash: false,
        scope: GlobalSearchScope::default(),
        per_file_cap,
        stop_after_first,
        global_cap: u32::MAX,
    }
}

/// How a test scan departs from the production defaults.
#[derive(Clone, Copy)]
struct ScanSetup<'a> {
    workers: usize,
    /// Workers the throttle aims to have waiting. Equal to `workers`, every
    /// worker scans from the start.
    readers: usize,
    skip_zero_windows: bool,
    /// When given, every segmented source is planned over these data ranges,
    /// as if the filesystem had reported its zero ranges; otherwise the plan
    /// probes like production does.
    data_ranges: Option<&'a [(u64, u64)]>,
}

impl ScanSetup<'_> {
    fn workers(workers: usize) -> Self {
        Self {
            workers,
            readers: workers,
            skip_zero_windows: true,
            data_ranges: None,
        }
    }
}

/// What one scan produced and how much it read.
struct ScanRun {
    /// Everything the workers handed to the drain thread (items without hits
    /// or read errors hand over nothing).
    outcomes: Vec<SourceOutcome>,
    /// Zero bytes that skipped the matcher.
    zero_bytes: u64,
    /// Bytes read.
    bytes: u64,
}

/// Scan `sources` with `layout` as `setup` says: one plan chunk, queued whole.
fn run_scan_with(
    image: &Arc<EvidenceSession>,
    sources: &[ScanSource],
    options: &GlobalSearchOptions,
    layout: ScanLayout,
    setup: ScanSetup<'_>,
) -> ScanRun {
    let matchers = MatcherSet::build_plan(&options.keys, &[], options.match_case, &[])
        .expect("build matchers");
    let guard = hole_guard(&matchers);
    let chunk = {
        let mut session = FsSession::new(image);
        match setup.data_ranges {
            Some(ranges) => {
                let guard = guard.expect("a keyword search skips zero ranges");
                plan_chunk_with(
                    &mut session,
                    sources.to_vec(),
                    options,
                    layout,
                    &mut |_, source| Some(keep_ranges(ranges, source.size_bytes, guard)),
                )
            }
            None => plan_chunk(&mut session, sources.to_vec(), options, layout, guard),
        }
    };
    let item_count = chunk.item_count();
    let queue = WorkQueue::default();
    queue.push(chunk);
    queue.close();
    let cancel = CancellationToken::new();
    let stop = AtomicBool::new(false);
    let pool = ScanPool {
        queue: &queue,
        matchers: &matchers,
        options,
        patterns: &options.keys,
        keyword_count: options.keys.len(),
        cancel_flag: &cancel,
        stop_flag: &stop,
        layout,
        zero_skip_len: if setup.skip_zero_windows {
            zero_skip_len(&matchers, layout)
        } else {
            0
        },
        throttle: Throttle::new(setup.workers, setup.readers),
        files_total: AtomicU64::new(0),
        files_done: AtomicU64::new(0),
        files_scanned: AtomicU64::new(0),
        stats: ScanStats::default(),
    };
    // Room for every outcome: nothing drains while the workers run.
    let (tx, rx) = sync_channel(item_count + 1);
    std::thread::scope(|scope| {
        for rank in 0..setup.workers {
            let tx = tx.clone();
            let pool = &pool;
            scope.spawn(move || {
                scan_worker(pool, rank, || Ok(Arc::clone(image)), &tx).expect("worker image");
            });
        }
    });
    drop(tx);
    ScanRun {
        outcomes: rx.into_iter().collect(),
        zero_bytes: pool.stats.zero_bytes.load(Ordering::Relaxed),
        bytes: pool.stats.bytes.load(Ordering::Relaxed),
    }
}

/// Scan `sources` with `workers` workers and return their outcomes.
fn run_scan(
    image: &Arc<EvidenceSession>,
    sources: &[ScanSource],
    options: &GlobalSearchOptions,
    layout: ScanLayout,
    workers: usize,
) -> Vec<SourceOutcome> {
    run_scan_with(image, sources, options, layout, ScanSetup::workers(workers)).outcomes
}

/// A `diskgap:` source over `[start, start + len)` of the image: a contiguous
/// image span, read in place.
fn image_span(start: u64, len: u64) -> ScanSource {
    ScanSource {
        node_id: format!("diskgap:{start:#x}:{len:#x}"),
        read_id: None,
        name: format!("gap {start}"),
        size_bytes: len,
        path: format!("gap {start}"),
        volume_key: String::new(),
        source_kind: "diskgap",
    }
}

/// One source covering the whole image.
fn whole_image_source(image: &EvidenceSession) -> ScanSource {
    image_span(0, image.len())
}

/// The records of the outcomes, sorted by offset, and the hit total. There
/// must be no read error.
fn collect_records(outcomes: Vec<SourceOutcome>) -> (Vec<GlobalSearchHit>, u64) {
    let mut records = Vec::new();
    let mut total = 0u64;
    for outcome in outcomes {
        assert!(!outcome.read_error);
        total += outcome.hit_count;
        records.extend(outcome.records);
    }
    records.sort_by(|left, right| {
        (left.file_offset, &left.encoding).cmp(&(right.file_offset, &right.encoding))
    });
    (records, total)
}

/// What a record says apart from its source: position, encoding, pattern,
/// count and contexts.
fn hit_facts(records: &[GlobalSearchHit]) -> Vec<(u64, u64, &str, &str, u64, &str, &str)> {
    records
        .iter()
        .map(|record| {
            (
                record.file_offset,
                record.match_len,
                record.encoding.as_str(),
                record.pattern.as_str(),
                record.match_count,
                record.context_preview.as_str(),
                record.context_full.as_str(),
            )
        })
        .collect()
}

/// Scan the whole image as one `diskgap:` source (ranged reads, so it is cut
/// into segments from two segments up). Returns the records sorted by offset
/// and the hit total.
fn scan_image(
    image: &Arc<EvidenceSession>,
    options: &GlobalSearchOptions,
    layout: ScanLayout,
    workers: usize,
) -> (Vec<GlobalSearchHit>, u64) {
    let sources = [whole_image_source(image)];
    collect_records(run_scan(image, &sources, options, layout, workers))
}

fn raw_image(dir: &Path, data: &[u8]) -> Arc<EvidenceSession> {
    let path = dir.join("disk.raw");
    std::fs::write(&path, data).expect("write raw fixture");
    Arc::new(EvidenceSession::open(&path).expect("open raw image"))
}

fn fixture() -> (tempfile::TempDir, Arc<EvidenceSession>, Vec<u8>, Vec<u64>) {
    let len = 300 * 1024;
    let upper = utf16le("PASSWORD");
    // In file order, not overlapping.
    let plants: Vec<(usize, &[u8])> = vec![
        (0, &b"password"[..]),
        (4090, &b"PassWord"[..]),          // across a 4 KiB window boundary
        (4096 * 3 - 30, &b"password"[..]), // trailing context in the next window
        (65536 - 4, &b"password"[..]),     // across a 64 KiB segment boundary
        (65536 + 20, &b"password"[..]),    // leading context in the previous segment
        (131_072 + 100, upper.as_slice()), // UTF-16LE
        (len - 70, &b"password"[..]),      // trailing context cut by end of file
        (len - 8, &b"PASSWORD"[..]),       // at the very end of the file
    ];
    let offsets = plants.iter().map(|(offset, _)| *offset as u64).collect();
    let data = planted_bytes(len, &plants);
    let temp = tempfile::tempdir().expect("tempdir");
    let image = raw_image(temp.path(), &data);
    (temp, image, data, offsets)
}

const SINGLE_WINDOW: ScanLayout = ScanLayout {
    chunk_bytes: 8 * 1024 * 1024,
    segment_bytes: 1024 * 1024 * 1024,
};

#[test]
fn single_window_scan_reports_every_plant_with_its_raw_context() {
    let (_temp, image, data, offsets) = fixture();
    let (records, total) = scan_image(&image, &options(1000, false), SINGLE_WINDOW, 1);
    assert_eq!(
        records
            .iter()
            .map(|record| record.file_offset)
            .collect::<Vec<_>>(),
        offsets.iter().copied().collect::<Vec<_>>()
    );
    assert_eq!(total, offsets.len() as u64);
    for record in &records {
        assert_eq!(record.match_count, total);
        let (start, end) = context_span(record.file_offset, record.match_len as usize);
        let raw = &data[start as usize..(end as usize).min(data.len())];
        let encoding = SearchEncoding::from_label(&record.encoding).expect("encoding label");
        let decoded = encoding.decode_to_string(raw);
        assert_eq!(
            record.context_full,
            context_full(&decoded, CONTEXT_FULL_CHARS, CONTEXT_FULL_LINES)
        );
        assert_eq!(
            record.context_preview,
            collapse_newlines(&decoded, CONTEXT_PREVIEW_CHARS)
        );
    }
}

#[test]
fn small_chunks_and_segments_match_the_single_window_scan() {
    let (_temp, image, _data, _offsets) = fixture();
    let options = options(1000, false);
    let (reference, reference_total) = scan_image(&image, &options, SINGLE_WINDOW, 1);
    // With windows smaller than the carry and the context, a pending trailing
    // context is completed over several windows.
    for chunk_bytes in [4096, 97, 37] {
        let layout = ScanLayout {
            chunk_bytes,
            segment_bytes: 64 * 1024,
        };
        for workers in [1, 4] {
            let (records, total) = scan_image(&image, &options, layout, workers);
            assert_eq!(
                total, reference_total,
                "chunk {chunk_bytes} workers {workers}"
            );
            assert_eq!(records, reference, "chunk {chunk_bytes} workers {workers}");
        }
    }
}

#[test]
fn streamed_sources_report_the_same_hits_as_in_place_reads() {
    let (_temp, image, data, _offsets) = fixture();
    let options = options(1000, false);
    let (reference, reference_total) = scan_image(&image, &options, SINGLE_WINDOW, 1);

    // A file of folder evidence has no in-place reader: its slabs reach the
    // scan window through the visitor.
    let folder = tempfile::tempdir().expect("tempdir");
    std::fs::write(folder.path().join("data.bin"), &data).expect("write folder fixture");
    let folder_image = Arc::new(EvidenceSession::open(folder.path()).expect("open folder"));
    let sources = [ScanSource {
        node_id: format!("folder:{}", hex::encode("data.bin")),
        read_id: None,
        name: "data.bin".to_string(),
        size_bytes: data.len() as u64,
        path: "/data.bin".to_string(),
        volume_key: String::new(),
        source_kind: "file",
    }];
    for chunk_bytes in [8 * 1024 * 1024, 4096, 97, 37] {
        let layout = ScanLayout {
            chunk_bytes,
            segment_bytes: 1024 * 1024 * 1024,
        };
        let (records, total) =
            collect_records(run_scan(&folder_image, &sources, &options, layout, 1));
        assert_eq!(total, reference_total, "chunk {chunk_bytes}");
        assert_eq!(
            hit_facts(&records),
            hit_facts(&reference),
            "chunk {chunk_bytes}"
        );
    }
}

#[test]
fn zero_windows_are_skipped_without_losing_hits_at_their_edges() {
    let chunk = 4096usize;
    let len = 64 * chunk;
    let le = utf16le("password");
    let be = utf16be("password");
    let mut data = vec![0u8; len];
    // Hits between long runs of zeroes. The zero bytes of the UTF-16 hits sit
    // on either side of a window boundary: the first byte of the BE hit is
    // the last byte of the (all-zero) window before it, the last byte of the
    // LE hit is the first byte of the (all-zero) window after it.
    let plants: [(usize, &[u8]); 5] = [
        (0, b"password"),
        (5 * chunk - 1, &be),
        (9 * chunk - (le.len() - 1), &le),
        (20 * chunk + 100, b"PASSWORD"),
        (len - 8, b"password"),
    ];
    for (offset, bytes) in plants {
        data[offset..offset + bytes.len()].copy_from_slice(bytes);
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let image = raw_image(temp.path(), &data);
    let sources = [whole_image_source(&image)];
    let options = options(1000, false);
    for (chunk_bytes, workers) in [(chunk, 1), (chunk, 4), (1000, 1), (64 * 1024, 2)] {
        let layout = ScanLayout {
            chunk_bytes,
            segment_bytes: 16 * chunk as u64,
        };
        let skipping = run_scan_with(
            &image,
            &sources,
            &options,
            layout,
            ScanSetup::workers(workers),
        );
        let matching_all = run_scan_with(
            &image,
            &sources,
            &options,
            layout,
            ScanSetup {
                skip_zero_windows: false,
                ..ScanSetup::workers(workers)
            },
        );
        assert_eq!(matching_all.zero_bytes, 0);
        assert!(
            skipping.zero_bytes > (len / 2) as u64,
            "chunk {chunk_bytes}: only {} zero bytes skipped",
            skipping.zero_bytes
        );
        let (skipping, skipping_total) = collect_records(skipping.outcomes);
        let (matching_all, matching_total) = collect_records(matching_all.outcomes);
        assert_eq!(skipping_total, matching_total, "chunk {chunk_bytes}");
        assert_eq!(skipping, matching_all, "chunk {chunk_bytes}");
        // Among zero bytes a UTF-16 hit shows up in both byte orders: the BE
        // pattern followed by a zero byte is the LE pattern one byte on, and
        // the other way round.
        let chunk = chunk as u64;
        assert_eq!(
            skipping
                .iter()
                .map(|record| record.file_offset)
                .collect::<Vec<_>>(),
            vec![
                0,
                5 * chunk - 1,
                5 * chunk,
                9 * chunk - 16,
                9 * chunk - 15,
                20 * chunk + 100,
                len as u64 - 8,
            ],
            "chunk {chunk_bytes}"
        );
    }
}

#[test]
fn keep_ranges_reach_back_by_the_guard_and_merge() {
    assert_eq!(
        keep_ranges(&[(100, 50), (160, 40), (1000, 10)], 1005, 20),
        vec![(80, 120), (980, 25)]
    );
    assert_eq!(keep_ranges(&[(0, 10)], 10, 20), vec![(0, 10)]);
    assert_eq!(keep_ranges(&[(50, 10)], 40, 5), Vec::<(u64, u64)>::new());
    assert_eq!(keep_ranges(&[], 10, 20), Vec::<(u64, u64)>::new());
}

#[test]
fn zero_ranges_of_large_sources_are_left_unread() {
    let segment = 16 * 1024usize;
    let len = 40 * segment;
    let be = utf16be("password");
    let le = utf16le("password");
    // Two blocks of data with zeroes between and around them. The data
    // ranges are reported from the first to the last non-zero byte: the
    // first block opens with a BE hit, whose leading 0x00 lies in the zero
    // range before it, and closes with an LE hit, whose trailing 0x00 lies in
    // the zero range after it.
    let first = (3 * segment + 100, 2 * segment);
    let second = (20 * segment, 3000);
    let mut data = vec![0u8; len];
    for (start, block_len) in [first, second] {
        let text = planted_bytes(block_len, &[(block_len / 2, &b"password"[..])]);
        data[start..start + block_len].copy_from_slice(&text);
    }
    data[first.0 - 1..first.0 - 1 + be.len()].copy_from_slice(&be);
    let le_start = first.0 + first.1 - (le.len() - 1);
    data[le_start..le_start + le.len()].copy_from_slice(&le);
    let temp = tempfile::tempdir().expect("tempdir");
    let image = raw_image(temp.path(), &data);
    let sources = [whole_image_source(&image)];
    let options = options(1000, false);
    let layout = ScanLayout {
        chunk_bytes: 4096,
        segment_bytes: segment as u64,
    };
    let ranges = [
        (first.0 as u64, first.1 as u64),
        (second.0 as u64, second.1 as u64),
    ];
    let whole = run_scan_with(
        &image,
        &sources,
        &options,
        layout,
        ScanSetup {
            skip_zero_windows: false,
            ..ScanSetup::workers(2)
        },
    );
    let whole_bytes = whole.bytes;
    let (reference, reference_total) = collect_records(whole.outcomes);
    assert_eq!(
        reference
            .iter()
            .map(|record| (record.file_offset, record.encoding.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (first.0 as u64 - 1, "UTF-16BE"),
            ((first.0 + first.1 / 2) as u64, "ASCII"),
            (le_start as u64, "UTF-16LE"),
            ((second.0 + second.1 / 2) as u64, "ASCII"),
        ]
    );
    assert_eq!(reference_total, 4);
    for workers in [1, 4] {
        let run = run_scan_with(
            &image,
            &sources,
            &options,
            layout,
            ScanSetup {
                data_ranges: Some(&ranges),
                ..ScanSetup::workers(workers)
            },
        );
        assert!(
            run.bytes < whole_bytes / 4,
            "read {} of {whole_bytes} bytes",
            run.bytes
        );
        let (records, total) = collect_records(run.outcomes);
        assert_eq!(total, reference_total, "workers {workers}");
        assert_eq!(records, reference, "workers {workers}");
    }
    // A source that is all zero ranges gets no segment and still counts as
    // done.
    let mut session = FsSession::new(&image);
    let chunk = plan_chunk_with(
        &mut session,
        sources.to_vec(),
        &options,
        layout,
        &mut |_, _| Some(Vec::new()),
    );
    assert_eq!((chunk.item_count(), chunk.unscanned_sources), (0, 1));
}

#[test]
fn many_segments_keep_the_earliest_hits_of_the_whole_source() {
    // A hit every 1 KiB over 16 segments: the segments' hits are merged and
    // cut early while they collect, and the result is still the hits with the
    // lowest offsets of the whole source.
    let len = 512 * 1024;
    let plants: Vec<(usize, &[u8])> = (0..len / 1024)
        .map(|index| (index * 1024 + 7, &b"password"[..]))
        .collect();
    let data = planted_bytes(len, &plants);
    let temp = tempfile::tempdir().expect("tempdir");
    let image = raw_image(temp.path(), &data);
    let options = options(3, false);
    let (reference, reference_total) = scan_image(&image, &options, SINGLE_WINDOW, 1);
    assert_eq!(reference_total, plants.len() as u64);
    assert_eq!(
        reference
            .iter()
            .map(|record| record.file_offset)
            .collect::<Vec<_>>(),
        vec![7, 1024 + 7, 2048 + 7]
    );
    let layout = ScanLayout {
        chunk_bytes: 4096,
        segment_bytes: 32 * 1024,
    };
    for workers in [1, 4] {
        let (records, total) = scan_image(&image, &options, layout, workers);
        assert_eq!(total, reference_total, "workers {workers}");
        assert_eq!(records, reference, "workers {workers}");
    }
}

#[test]
fn the_throttle_changes_who_scans_not_what_is_found() {
    let (_temp, image, data, _offsets) = fixture();
    let options = options(1000, false);
    let layout = ScanLayout {
        chunk_bytes: 4096,
        segment_bytes: 32 * 1024,
    };
    // Small sources that share batches, one source of a few windows and one
    // large enough to be cut into segments.
    let small = 2048u64;
    let mut sources: Vec<ScanSource> = (0..40)
        .map(|index| image_span(index * small, small))
        .collect();
    sources.push(image_span(40 * small, 20 * 1024));
    sources.push(image_span(100 * 1024, data.len() as u64 - 100 * 1024));
    let facts = |run: ScanRun| {
        let mut found: Vec<(String, u64, u64)> = run
            .outcomes
            .into_iter()
            .flat_map(|outcome| {
                assert!(!outcome.read_error);
                outcome.records
            })
            .map(|record| (record.node_id, record.file_offset, record.match_count))
            .collect();
        found.sort();
        found
    };
    let everyone = facts(run_scan_with(
        &image,
        &sources,
        &options,
        layout,
        ScanSetup::workers(4),
    ));
    assert!(!everyone.is_empty());
    // With fewer admitted than started, the workers ranked past the limit
    // wait and leave once the queue is drained.
    for readers in [1, 2] {
        let throttled = facts(run_scan_with(
            &image,
            &sources,
            &options,
            layout,
            ScanSetup {
                readers,
                ..ScanSetup::workers(4)
            },
        ));
        assert_eq!(throttled, everyone, "readers {readers}");
    }
}

/// Enough reported worker time for the throttle to review its limit at once.
const REVIEWED_BATCH: u64 = 2_000_000_000;

/// A throttle for `workers` workers that aims at `waiters` of them waiting,
/// on a CPU clock the test advances by adding nanoseconds to the counter.
fn throttle_on_a_test_clock(workers: usize, waiters: usize) -> (Throttle, Arc<AtomicU64>) {
    let user_nanos = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&user_nanos);
    let throttle = Throttle::with_cpu_clock(
        workers,
        waiters,
        Box::new(move || Some(Duration::from_nanos(clock.load(Ordering::Relaxed)))),
    );
    (throttle, user_nanos)
}

#[test]
fn the_throttle_sets_its_limit_by_the_share_of_time_spent_waiting() {
    // (CPU nanoseconds used during one batch, workers admitted) for a pool of
    // 32 that aims at 10 workers waiting.
    for (user_nanos, limit) in [
        // Nothing computed: as many workers as may wait.
        (0, 10),
        (REVIEWED_BATCH / 5, 13),
        (REVIEWED_BATCH / 2, 20),
        // Mostly computing: the whole pool. Other threads decoding for the
        // workers can make the CPU time exceed the workers' own.
        (REVIEWED_BATCH * 3 / 4, 32),
        (REVIEWED_BATCH, 32),
        (REVIEWED_BATCH * 2, 32),
    ] {
        let (throttle, clock) = throttle_on_a_test_clock(32, 10);
        assert_eq!(throttle.limit(), 10, "the limit starts at its lowest");
        clock.fetch_add(user_nanos, Ordering::Relaxed);
        throttle.report(REVIEWED_BATCH);
        assert_eq!(throttle.limit(), limit, "CPU time {user_nanos}");
    }
    // Too little reported to judge by: the limit stays.
    let (throttle, clock) = throttle_on_a_test_clock(32, 10);
    clock.fetch_add(1_000, Ordering::Relaxed);
    throttle.report(1_000);
    assert_eq!(throttle.limit(), 10);
    // Later batches outweigh earlier ones.
    clock.fetch_add(REVIEWED_BATCH, Ordering::Relaxed);
    throttle.report(REVIEWED_BATCH);
    assert_eq!(throttle.limit(), 32);
    for _ in 0..4 {
        throttle.report(REVIEWED_BATCH);
    }
    assert_eq!(throttle.limit(), 10);
    // As many may wait as there are workers: nothing to limit.
    let (unlimited, _clock) = throttle_on_a_test_clock(8, 8);
    unlimited.report(REVIEWED_BATCH);
    assert_eq!(unlimited.limit(), 8);
    unlimited.admit(7, || true);
    // Without CPU time, waiting cannot be told from computing: every worker
    // is admitted from the start.
    let blind = Throttle::with_cpu_clock(32, 10, Box::new(|| None));
    assert_eq!(blind.limit(), 32);
    blind.report(REVIEWED_BATCH);
    assert_eq!(blind.limit(), 32);
}

#[test]
fn workers_past_the_limit_wait_until_it_rises_or_the_scan_ends() {
    let (throttle, clock) = throttle_on_a_test_clock(4, 1);
    // Rank 0 is admitted from the start, and a stopped scan holds nobody.
    throttle.admit(0, || true);
    throttle.admit(3, || false);
    // A higher limit admits the worker that waited for it.
    std::thread::scope(|scope| {
        scope.spawn(|| throttle.admit(3, || true));
        clock.fetch_add(REVIEWED_BATCH, Ordering::Relaxed);
        throttle.report(REVIEWED_BATCH);
    });
    assert_eq!(throttle.limit(), 4);

    // Opening admits everyone, whatever is reported afterwards.
    let (throttle, _clock) = throttle_on_a_test_clock(4, 1);
    std::thread::scope(|scope| {
        scope.spawn(|| throttle.admit(3, || true));
        throttle.open();
    });
    throttle.report(REVIEWED_BATCH);
    throttle.admit(3, || true);
}

#[test]
fn per_file_cap_keeps_the_earliest_hits_in_both_modes() {
    let (_temp, image, _data, offsets) = fixture();
    let options = options(3, false);
    let segmented = ScanLayout {
        chunk_bytes: 4096,
        segment_bytes: 64 * 1024,
    };
    for (layout, workers) in [(SINGLE_WINDOW, 1), (segmented, 4)] {
        let (records, total) = scan_image(&image, &options, layout, workers);
        assert_eq!(total, offsets.len() as u64);
        assert_eq!(
            records
                .iter()
                .map(|record| record.file_offset)
                .collect::<Vec<_>>(),
            offsets[..3].to_vec()
        );
        assert!(records.iter().all(|record| record.match_count == total));
    }
}

#[test]
fn stop_after_first_keeps_one_hit_with_full_context() {
    let (_temp, image, _data, _offsets) = fixture();
    let (reference, _) = scan_image(&image, &options(1000, false), SINGLE_WINDOW, 1);
    let tiny = ScanLayout {
        chunk_bytes: 37,
        segment_bytes: 64 * 1024,
    };
    let (records, total) = scan_image(&image, &options(1000, true), tiny, 1);
    assert_eq!(total, 1);
    let mut expected = reference[0].clone();
    expected.match_count = 1;
    assert_eq!(records, vec![expected]);
}

#[test]
fn unseekable_sources_are_not_split() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("evidence.zip");
    let mut archive = zip::ZipWriter::new(std::fs::File::create(&path).expect("create archive"));
    let compressed = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    archive
        .start_file("big.bin", compressed)
        .expect("start member");
    archive
        .write_all(&vec![b'x'; 200 * 1024])
        .expect("write member");
    archive.finish().expect("finish archive");
    let image = Arc::new(EvidenceSession::open(&path).expect("open ZIP evidence"));
    let sources = vec![ScanSource {
        node_id: format!("zip:{}", hex::encode("big.bin")),
        read_id: None,
        name: "big.bin".to_string(),
        size_bytes: 200 * 1024,
        path: "/big.bin".to_string(),
        volume_key: String::new(),
        source_kind: "file",
    }];
    let layout = ScanLayout {
        chunk_bytes: 4096,
        segment_bytes: 64 * 1024,
    };
    let mut session = FsSession::new(&image);
    let chunk = plan_chunk(&mut session, sources, &options(100, false), layout, None);
    assert_eq!(chunk.unscanned_sources, 0);
    assert_eq!(chunk.item_count(), 1);
    assert!(chunk.items[0].segment.is_none());
}

#[test]
fn files_without_a_data_stream_scan_as_empty_not_as_read_errors() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/vhd/tests/data/ntfs_fixed.vhd");
    let image = Arc::new(EvidenceSession::open(&path).expect("open NTFS VHD fixture"));
    let partition_id = image
        .partitions
        .iter()
        .find(|partition| partition.kind == PartitionKind::Ntfs)
        .expect("NTFS partition")
        .id;
    let source = |record: u64| ScanSource {
        node_id: format!("ntfs:part:{partition_id}:{record}"),
        read_id: None,
        name: format!("record {record}"),
        size_bytes: 1,
        path: format!("/record {record}"),
        volume_key: format!("part:{partition_id}"),
        source_kind: "file",
    };
    // MFT record 9 is $Secure: its named $SDS stream and indexes, no unnamed $DATA.
    let secure = source(9);
    let missing = FsSession::new(&image)
        .stream_file(&secure.node_id, 4096, |_| Ok(()))
        .expect_err("$Secure has no unnamed $DATA");
    assert!(missing.downcast_ref::<MissingDataStream>().is_some());
    let options = options(100, false);
    let outcomes = run_scan(&image, &[secure], &options, SINGLE_WINDOW, 1);
    assert!(outcomes.iter().all(|outcome| !outcome.read_error));

    // A record that cannot be read at all is still a read error.
    let outcomes = run_scan(
        &image,
        &[source(u64::from(u32::MAX))],
        &options,
        SINGLE_WINDOW,
        1,
    );
    assert_eq!(
        outcomes
            .iter()
            .map(|outcome| outcome.read_error)
            .collect::<Vec<_>>(),
        vec![true]
    );
}

#[test]
fn batches_group_neighbours_and_isolate_large_units() {
    let source = |name: &str, size_bytes: u64| ScanSource {
        node_id: name.to_string(),
        read_id: None,
        name: name.to_string(),
        size_bytes,
        path: format!("/{name}"),
        volume_key: String::new(),
        source_kind: "file",
    };
    // 70 small files, one of 5 MiB, then 3 more small ones.
    let mut sources: Vec<ScanSource> = (0..70)
        .map(|index| source(&format!("s{index}"), 1024))
        .collect();
    sources.push(source("big", 5 * 1024 * 1024));
    sources.extend((0..3).map(|index| source(&format!("t{index}"), 1024)));
    let work: Vec<WorkItem> = (0..sources.len())
        .map(|source_idx| WorkItem {
            source_idx,
            segment: None,
        })
        .collect();
    assert_eq!(
        batch_ranges(&work, &sources),
        vec![(0, 64), (64, 70), (70, 71), (71, 74)]
    );
}

/// A plan chunk of `count` empty batches: enough for the queue, which only
/// counts and orders batches.
fn chunk_of_batches(count: usize) -> PlanChunk {
    PlanChunk {
        sources: Vec::new(),
        items: Vec::new(),
        batches: vec![(0, 0); count],
        unscanned_sources: 0,
    }
}

#[test]
fn the_queue_hands_out_batches_in_order_until_it_is_closed_and_drained() {
    let queue = WorkQueue::default();
    queue.push(chunk_of_batches(3));
    queue.push(chunk_of_batches(2));
    // A worker that waits for a batch gets the ones queued after it started
    // waiting, and wakes up empty-handed when the queue closes.
    let claimed = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let mut claimed = Vec::new();
            while let Some((_, batch)) = queue.next() {
                claimed.push(batch);
            }
            claimed
        });
        queue.push(chunk_of_batches(1));
        queue.close();
        waiting.join().expect("claiming thread")
    });
    assert_eq!(claimed, vec![0, 1, 2, 0, 1, 0]);
    assert!(queue.next().is_none());
}

#[test]
fn collapse_and_context_caps() {
    assert_eq!(collapse_newlines("a\nb\r\nc", 100), "a / b / c");
    let long = "x".repeat(300);
    assert_eq!(collapse_newlines(&long, 50).chars().count(), 50);
    let multi = "l1\nl2\nl3\nl4";
    assert_eq!(context_full(multi, 100, 3).lines().count(), 3);
}
