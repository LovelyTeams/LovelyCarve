//! Orchestration of one global search: the planner, the worker pool and the
//! drain that numbers and stores the hits.
use super::*;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::platform::cpu_time::process_user_time;

/// Sources the planner plans and queues at a time.
const PLAN_CHUNK_SOURCES: usize = 2048;

/// Lock recovery after a worker panic: one panic must not fail the search.
pub(super) fn recover_poison<T>(result: std::sync::LockResult<T>) -> T {
    result.unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Workers on a container image (EWF / VMDK / VHD(X) / PMFX) each reopen it.
/// Those readers can read concurrently, but with a handle of its own a worker
/// also has its own block and decoder caches instead of every worker
/// contending for one cache lock. Every other source is shared.
pub(super) fn worker_reopen_path(image: &EvidenceSession) -> Option<&Path> {
    matches!(
        image.info().source_format,
        ImageFormat::Ewf
            | ImageFormat::Vmdk
            | ImageFormat::Vhd
            | ImageFormat::Vhdx
            | ImageFormat::Pmfx
    )
    .then_some(image.path.as_path())
}

/// The image handle a worker reads through: reopened when needed, shared
/// otherwise.
pub(super) fn worker_image(
    image: &Arc<EvidenceSession>,
    reopen_path: Option<&Path>,
) -> anyhow::Result<Arc<EvidenceSession>> {
    match reopen_path {
        Some(path) => EvidenceSession::open(path).map(Arc::new),
        None => Ok(Arc::clone(image)),
    }
}

/// Record the first failure of the planner or a worker and stop the scan.
fn fail_scan(
    first_error: &std::sync::Mutex<Option<anyhow::Error>>,
    pool: &ScanPool<'_>,
    error: anyhow::Error,
) {
    recover_poison(first_error.lock()).get_or_insert(error);
    pool.stop_flag.store(true, Ordering::Relaxed);
}

/// The engine entry point. A planner thread resolves the scope and streams
/// batches of work to the pool while the pool is already scanning; this
/// thread drains the outcomes (numbers the hits, stores them in batches,
/// throttles progress, enforces the global cap) and finally fills in the
/// source hashes. A cancelled search keeps what it has stored and returns a
/// `status=cancelled` summary, not an error.
pub fn run_global_search(params: &GlobalSearchParams<'_>) -> anyhow::Result<GlobalSearchSummary> {
    let started = Instant::now();
    let global_cap = params.options.global_cap.max(1) as u64;
    let layout = ScanLayout::default();
    let reopen_path = worker_reopen_path(params.image);
    let workers = params
        .tuning
        .workers
        .unwrap_or_else(|| {
            thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1)
        })
        .clamp(1, MAX_SEARCH_WORKERS);
    let readers = params
        .tuning
        .readers
        .unwrap_or(WAITING_WORKERS)
        .clamp(1, workers);
    let user_time_at_start = process_user_time();

    let mut writer = HitWriter::open(params.case_dir, params.image_id, params.search_id)?;
    let stop_flag = AtomicBool::new(false);
    let queue = WorkQueue::default();
    let pool = ScanPool {
        queue: &queue,
        matchers: params.matchers,
        options: params.options,
        patterns: params.patterns,
        keyword_count: params.keyword_count,
        cancel_flag: params.cancel_flag,
        stop_flag: &stop_flag,
        layout,
        zero_skip_len: zero_skip_len(params.matchers, layout),
        throttle: Throttle::new(workers, readers),
        files_total: AtomicU64::new(0),
        files_done: AtomicU64::new(0),
        files_scanned: AtomicU64::new(0),
        stats: ScanStats::default(),
    };
    let first_error = std::sync::Mutex::new(None::<anyhow::Error>);
    let unreadable = std::sync::Mutex::new(UnreadableDirectories::default());
    let plan_ms = AtomicU64::new(0);
    let (tx, rx) = sync_channel::<SourceOutcome>(workers.saturating_mul(8).max(8));

    let mut next_ordinal: u64 = 0;
    let mut pending_hits: Vec<GlobalSearchHit> = Vec::new();
    // A hit write that failed with the retry backlog full: the workers are
    // stopped, nothing more is stored mid-scan, and the search fails with it.
    let mut write_error: Option<anyhow::Error> = None;
    // Sources with hits, each once (CalcHash reads them a second time). A
    // source is identified by its plan chunk and its index there; the chunks
    // stay alive in `matched_sources`, so their addresses are not reused.
    let mut matched_source_set: HashSet<(*const PlanChunk, usize)> = HashSet::new();
    let mut matched_sources: Vec<(Arc<PlanChunk>, usize)> = Vec::new();
    let mut last_flush = Instant::now();
    let mut last_progress = Instant::now();
    let mut matched_file_count: u64 = 0;
    let mut total_matches: u64 = 0;
    let mut read_errors: u64 = 0;
    let mut truncated = false;

    thread::scope(|scope| {
        {
            let pool = &pool;
            let first_error = &first_error;
            let unreadable = &unreadable;
            let plan_ms = &plan_ms;
            scope.spawn(move || {
                // Closing the queue is what lets the workers finish.
                let closing = CloseOnDrop(pool.queue);
                let planned = plan_sources(params, pool, layout);
                drop(closing);
                plan_ms.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                match planned {
                    Ok(found) => *recover_poison(unreadable.lock()) = found,
                    Err(error) => fail_scan(first_error, pool, error),
                }
            });
        }
        for rank in 0..workers {
            let tx = tx.clone();
            let pool = &pool;
            let first_error = &first_error;
            scope.spawn(move || {
                let open_image = || worker_image(params.image, reopen_path);
                if let Err(error) = scan_worker(pool, rank, open_image, &tx) {
                    fail_scan(first_error, pool, error);
                }
            });
        }
        drop(tx);
        let report_progress = |total_matches: u64, matched_file_count: u64| {
            (params.on_progress)(
                pool.files_done.load(Ordering::Relaxed),
                pool.files_total.load(Ordering::Relaxed),
                total_matches,
                matched_file_count,
            );
        };
        loop {
            let flush_due = match rx.recv_timeout(FLUSH_THROTTLE) {
                Ok(outcome) => {
                    if outcome.read_error {
                        read_errors += 1;
                    }
                    if outcome.hit_count > 0 || !outcome.records.is_empty() {
                        let source = (Arc::as_ptr(&outcome.chunk), outcome.source_idx);
                        if matched_source_set.insert(source) {
                            matched_file_count += 1;
                            matched_sources.push((outcome.chunk, outcome.source_idx));
                        }
                        total_matches += outcome.hit_count;
                        for mut record in outcome.records {
                            record.hit_seq = next_ordinal;
                            next_ordinal += 1;
                            pending_hits.push(record);
                        }
                        if total_matches >= global_cap {
                            truncated = true;
                            stop_flag.store(true, Ordering::Relaxed);
                        }
                    }
                    if last_progress.elapsed() >= FLUSH_THROTTLE {
                        report_progress(total_matches, matched_file_count);
                        last_progress = Instant::now();
                    }
                    pending_hits.len() >= HIT_FLUSH_EVERY || last_flush.elapsed() >= FLUSH_THROTTLE
                }
                Err(RecvTimeoutError::Timeout) => {
                    report_progress(total_matches, matched_file_count);
                    last_progress = Instant::now();
                    true
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if flush_due && write_error.is_none() && !pending_hits.is_empty() {
                if let Err(err) = flush_hits(&mut writer, &mut pending_hits) {
                    write_error = Some(err);
                    stop_flag.store(true, Ordering::Relaxed);
                }
                last_flush = Instant::now();
            }
        }
    });
    // The final write has no later batch to retry with, so a failure fails
    // the search: it must not report completion with hits missing. A scan
    // that stopped on a full backlog still writes what it holds first.
    let final_flush =
        write_batch(&mut pending_hits, |hits| writer.append(hits)).and_then(|()| writer.flush());

    if let Some(err) = recover_poison(first_error.into_inner()) {
        return Err(err);
    }
    if let Some(err) = write_error {
        return Err(err);
    }
    final_flush.with_context(|| {
        format!(
            "保存搜索命中失败（{} 条未保存）",
            pending_hits.len().max(writer.pending())
        )
    })?;

    let cancelled = params.cancel_flag.is_cancelled();
    let files_total = pool.files_total.load(Ordering::Relaxed);
    let stage_ms = |nanos: &AtomicU64| nanos.load(Ordering::Relaxed) / 1_000_000;
    // Stage times are summed over the workers. `busy_ms` is the time they
    // spent scanning, all stages included: over `scan_ms` it is the average
    // number of workers at work. `user_ms` is the user-mode CPU time the
    // process used meanwhile (0 where the platform does not report it): the
    // part of `busy_ms` it does not cover was spent waiting.
    let user_ms = process_user_time()
        .zip(user_time_at_start)
        .map_or(0, |(now, start)| now.saturating_sub(start).as_millis());
    tracing::info!(
        "global_search stages sources={files_total} workers={workers} readers={readers} plan_ms={} scan_ms={} bytes={} zero_bytes={} busy_ms={} user_ms={user_ms} read_ms={} copy_ms={} match_ms={} record_ms={}",
        plan_ms.load(Ordering::Relaxed),
        started.elapsed().as_millis(),
        pool.stats.bytes.load(Ordering::Relaxed),
        pool.stats.zero_bytes.load(Ordering::Relaxed),
        stage_ms(&pool.stats.busy_nanos),
        stage_ms(&pool.stats.read_nanos),
        stage_ms(&pool.stats.copy_nanos),
        stage_ms(&pool.stats.match_nanos),
        stage_ms(&pool.stats.record_nanos),
    );

    if params.options.calc_hash && !matched_sources.is_empty() && !cancelled {
        let matched: Vec<&ScanSource> = matched_sources
            .iter()
            .map(|(chunk, index)| &chunk.sources[*index])
            .collect();
        let hash_workers = workers.min(MAX_HASH_WORKERS);
        fill_source_hashes(params, &matched, hash_workers, &mut writer)?;
    }

    let files_scanned = pool.files_scanned.load(Ordering::Relaxed);
    let unreadable = recover_poison(unreadable.into_inner());
    read_errors += unreadable.count;
    let record_count = next_ordinal;
    let status = if cancelled { "cancelled" } else { "success" };
    Ok(GlobalSearchSummary {
        search_id: params.search_id.to_string(),
        status: status.to_string(),
        keyword_list: params.patterns[..params.keyword_count.min(params.patterns.len())].to_vec(),
        regex_list: params.patterns[params.keyword_count.min(params.patterns.len())..].to_vec(),
        codepages: params.options.codepages.clone(),
        matched_file_count,
        total_matches,
        record_count,
        elapsed_ms: started.elapsed().as_millis() as u64,
        files_scanned,
        files_total,
        read_errors,
        unreadable,
        truncated,
    })
}

/// The planner: resolve the scope in row order, plan the sources a chunk at a
/// time and queue their batches. It runs ahead of the scan at its own speed
/// and stops early once the scan is cancelled or stopped; the caller closes
/// the queue. Returns the directories in scope that could not be read.
fn plan_sources(
    params: &GlobalSearchParams<'_>,
    pool: &ScanPool<'_>,
    layout: ScanLayout,
) -> anyhow::Result<UnreadableDirectories> {
    let guard = hole_guard(params.matchers);
    let mut session = FsSession::new(params.image);
    let mut queue_chunk = |sources: Vec<ScanSource>| {
        pool.files_total
            .fetch_add(sources.len() as u64, Ordering::Relaxed);
        let chunk = plan_chunk(&mut session, sources, params.options, layout, guard);
        pool.files_done
            .fetch_add(chunk.unscanned_sources, Ordering::Relaxed);
        pool.queue.push(chunk);
    };
    let mut pending: Vec<ScanSource> = Vec::with_capacity(PLAN_CHUNK_SOURCES);
    let unreadable = for_each_source(params, &mut |source| {
        pending.push(source);
        if pending.len() < PLAN_CHUNK_SOURCES {
            return true;
        }
        queue_chunk(std::mem::replace(
            &mut pending,
            Vec::with_capacity(PLAN_CHUNK_SOURCES),
        ));
        pool.keep_going()
    })?;
    if !pending.is_empty() && pool.keep_going() {
        queue_chunk(pending);
    }
    Ok(unreadable)
}

/// Write a whole buffer and clear it only on success. A failed write leaves
/// the buffer as it was (its transaction rolled back), to be retried whole
/// with the next batch: hits are `INSERT OR REPLACE` by sequence number and
/// hashes are an `UPDATE` by source, so a retry is idempotent.
pub(super) fn write_batch<T>(
    buffer: &mut Vec<T>,
    write: impl FnOnce(&[T]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if !buffer.is_empty() {
        write(buffer)?;
        buffer.clear();
    }
    Ok(())
}

/// A write while the scan is running: data that failed to store stays in the
/// buffer for the next batch and only a warning is logged. It becomes an
/// error once `backlog_limit` rows have piled up unwritten.
pub(super) fn write_batch_or_defer<T>(
    buffer: &mut Vec<T>,
    backlog_limit: usize,
    write: impl FnOnce(&[T]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    match write_batch(buffer, write) {
        Err(err) if buffer.len() < backlog_limit => {
            tracing::warn!(
                "global_search writeback failed, {} rows kept for retry: {err:#}",
                buffer.len()
            );
            Ok(())
        }
        result => result,
    }
}

/// The drain's batched hit write. Hits that fail to store stay in `pending`
/// and are retried with the next batch, never dropped; past
/// [`HIT_RETRY_BACKLOG`] unwritten hits it returns the error and the caller
/// stops the scan.
pub(super) fn flush_hits(
    writer: &mut HitWriter,
    pending: &mut Vec<GlobalSearchHit>,
) -> anyhow::Result<()> {
    write_batch_or_defer(pending, HIT_RETRY_BACKLOG, |hits| writer.append(hits))
        .with_context(|| format!("保存搜索命中失败（{} 条未保存）", pending.len()))
}
