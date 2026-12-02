//! End-to-end global-search benchmark. Create a case for a real image and publish its volume
//! indexes. Cache the indexes in the working directory for later runs. Call
//! `core::search::global_search::run_global_search` directly to use the same engine path as
//! `global_search_start`: resolve the scope, scan in the worker pool, collect hit context, persist
//! results, and run CalcHash. Print a summary and elapsed times.
//!
//! Usage:
//!
//! ```text
//! just run-example-fast bench_global_search <image> <work_dir> [options]
//! --keys a,b           Comma-separated keywords (default: password)
//! --regex R            Regular expression (repeatable)
//! --codepages A,B      Encodings (UI defaults: UTF-8, GBK, UTF-16LE, UTF-16BE)
//! --match-case         Match case
//! --per-file-cap N     Max hits per file (default: 100)
//! --global-cap N       Max total hits (default: 200000)
//! --stop-after-first   Stop after the first hit in each file
//! --calc-hash          Add MD5 and SHA-256 for sources with hits
//! --no-deleted         Exclude deleted files
//! --partitions K,L     Restrict the scan to these volume keys
//! --repeat N           Number of runs (default: 1)
//!   --workers N          scan workers (default: one per logical core)
//!   --readers N          reads to keep in flight (default: the engine's target);
//!                        equal to --workers, every worker scans all the time
//! --rebuild            Discard cached indexes and rebuild them
//!   --explain            time the listing of scannable files and print its first rows
//! --check-context      Read back each hit after scanning and compare the reconstructed context
//!                      with the saved context. Decode the hit interval and verify the pattern
//!                      matches at the recorded byte offset.
//! --result-digest      Print the canonical SHA-256 of all results, ignoring scheduling-dependent
//!                      hit_seq. This lets us compare hits, encodings, context, and per-file counts.
//! --verify N           Sample N files plus every file at least 128 MiB. Compare SHA-256 from
//!                      full streaming, chunked read_file_range, and odd-sized stream_file_range
//!                      reads to verify that random and streaming reads produce the same bytes.
//!                        The in-place reader (`with_range_reader`, reading into a
//!                        buffer that still holds stale bytes) is compared as a
//!                        fourth path.
//!   --verify-max-mib N   leave files larger than N MiB out of `--verify`
//! ```

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::casework::case::{
    self, CaseState, CreateCaseOptions, EvidenceRef, VolumePublish,
};
use lovelycarve_lib::core::casework::case_ledger_volumes::{
    self, IndexedVolume, VolumePublication,
};
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::{
    logical_volume_partition, DEFAULT_MAX_SNAPSHOT_ENTRIES,
};
use lovelycarve_lib::core::catalog::volume_index::{self, IndexSource};
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::fs_all::FsAll;
use lovelycarve_lib::core::filesystem::tree::fs_tree::FsSession;
use lovelycarve_lib::core::search::global_search::{
    self, GlobalSearchOptions, GlobalSearchParams, GlobalSearchScope, ScanTuning,
};
use lovelycarve_lib::core::search::global_search_store;
use lovelycarve_lib::core::search::keyword::keyword_search::MatcherSet;
use lovelycarve_lib::core::{casework::case_ledger, casework::case_paths};
use tokio_util::sync::CancellationToken;

/// Use a fixed evidence ID independent of the runtime image handle, so repeat runs can reuse
/// indexes.
const BENCH_IMAGE_ID: &str = "bench";

struct Args {
    image: String,
    work_dir: PathBuf,
    keys: Vec<String>,
    regexes: Vec<String>,
    codepages: Vec<String>,
    match_case: bool,
    per_file_cap: u32,
    global_cap: u32,
    stop_after_first: bool,
    calc_hash: bool,
    search_deleted: bool,
    partitions: Vec<String>,
    repeat: usize,
    rebuild: bool,
    explain: bool,
    verify: usize,
    check_context: bool,
    result_digest: bool,
    workers: Option<usize>,
    readers: Option<usize>,
    verify_max_bytes: u64,
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_args() -> anyhow::Result<Args> {
    let mut raw = std::env::args().skip(1);
    let usage = "usage: bench_global_search <image> <work_dir> [options]";
    let image = raw.next().context(usage)?;
    let work_dir = PathBuf::from(raw.next().context(usage)?);
    let mut args = Args {
        image,
        work_dir,
        keys: Vec::new(),
        regexes: Vec::new(),
        codepages: split_list("UTF-8,GBK,UTF-16LE,UTF-16BE"),
        match_case: false,
        per_file_cap: 100,
        global_cap: 200_000,
        stop_after_first: false,
        calc_hash: false,
        search_deleted: true,
        partitions: Vec::new(),
        repeat: 1,
        rebuild: false,
        explain: false,
        verify: 0,
        check_context: false,
        result_digest: false,
        workers: None,
        readers: None,
        verify_max_bytes: u64::MAX,
    };
    while let Some(flag) = raw.next() {
        let mut value = |name: &str| raw.next().with_context(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--keys" => args.keys = split_list(&value("--keys")?),
            "--regex" => args.regexes.push(value("--regex")?),
            "--codepages" => args.codepages = split_list(&value("--codepages")?),
            "--match-case" => args.match_case = true,
            "--per-file-cap" => args.per_file_cap = value("--per-file-cap")?.parse()?,
            "--global-cap" => args.global_cap = value("--global-cap")?.parse()?,
            "--stop-after-first" => args.stop_after_first = true,
            "--calc-hash" => args.calc_hash = true,
            "--no-deleted" => args.search_deleted = false,
            "--partitions" => args.partitions = split_list(&value("--partitions")?),
            "--repeat" => args.repeat = value("--repeat")?.parse::<usize>()?.max(1),
            "--rebuild" => args.rebuild = true,
            "--explain" => args.explain = true,
            "--verify" => args.verify = value("--verify")?.parse()?,
            "--check-context" => args.check_context = true,
            "--result-digest" => args.result_digest = true,
            "--workers" => args.workers = Some(value("--workers")?.parse()?),
            "--readers" => args.readers = Some(value("--readers")?.parse()?),
            "--verify-max-mib" => {
                let mib: u64 = value("--verify-max-mib")?.parse()?;
                args.verify_max_bytes = mib.saturating_mul(1024 * 1024);
            }
            other => anyhow::bail!("unknown option {other}\n{usage}"),
        }
    }
    if args.keys.is_empty() && args.regexes.is_empty() {
        args.keys.push("password".to_string());
    }
    Ok(args)
}

/// Open or create the benchmark case and register the image as evidence.
fn open_bench_case(case_dir: &Path, image: &EvidenceSession) -> anyhow::Result<CaseState> {
    let mut case = if case_paths::ledger_path(case_dir).is_file() {
        case::open_case(case_dir)?
    } else {
        case::create_case(
            case_dir,
            CreateCaseOptions {
                name: "bench_global_search".to_string(),
                ..CreateCaseOptions::default()
            },
        )?
    };
    let info = image.info();
    case.register_evidence(&EvidenceRef {
        image_id: BENCH_IMAGE_ID.to_string(),
        path: info.path,
        source_format: info.source_format,
        size_bytes: info.size_bytes,
        added_at: case_ledger::now(),
        platform: None,
        manual_platform: None,
        evidence_type: None,
        parent_image_id: None,
    })?;
    Ok(case)
}

/// Snapshot and index every volume a case indexes and publish them through the
/// case; existing indexes are reused unless `rebuild`. A logical volume is in
/// its partition's index, so it gets none of its own.
fn ensure_index(
    image: &Arc<EvidenceSession>,
    case: &mut CaseState,
    rebuild: bool,
) -> anyhow::Result<()> {
    // Earlier builds of this benchmark also indexed logical volumes on their
    // own, so each search read their files twice.
    let doubled: Vec<String> = case
        .volumes()
        .iter()
        .filter(|record| {
            record.image_id == BENCH_IMAGE_ID
                && logical_volume_partition(&record.volume_key).is_some()
        })
        .map(|record| record.volume_key.clone())
        .collect();
    for volume_key in doubled {
        println!("index:   drop {volume_key} (its partition's index holds it)");
        case.drop_volume(BENCH_IMAGE_ID, &volume_key)?;
    }
    let existing = case_ledger_volumes::indexed_volumes(&case.dir, BENCH_IMAGE_ID)?;
    if !existing.is_empty() && !rebuild {
        println!("index:   reuse {} volumes", existing.len());
        return Ok(());
    }
    let cancel = CancellationToken::new();
    let fingerprint = image.evidence_fingerprint();
    for entry in FsAll::for_image(image).entries() {
        if let Some(partition) = logical_volume_partition(&entry.volume_key) {
            println!(
                "index:   {} ({:?}) is in the index of {partition}",
                entry.volume_key, entry.kind
            );
            continue;
        }
        let started = Instant::now();
        let built_at = case_ledger::now();
        let walked = match volume_index::walk_volume_index(
            image,
            &IndexSource {
                image_id: BENCH_IMAGE_ID,
                volume_key: &entry.volume_key,
                vol_id: entry.vol_id,
                built_at: &built_at,
                fingerprint: &fingerprint,
                truncated: false,
            },
            DEFAULT_MAX_SNAPSHOT_ENTRIES,
            &cancel,
            &mut |_| {},
            &mut |_| {},
        ) {
            Ok(walked) => walked,
            Err(err) => {
                println!(
                    "index:   skip {} ({:?}): {err:#}",
                    entry.volume_key, entry.kind
                );
                continue;
            }
        };
        let staged = volume_index::staged_index_path(&case.staging_dir(), &entry.volume_key);
        volume_index::write_verified(&walked.built, &staged)?;
        let published = case.publish_volume(
            &staged,
            VolumePublication {
                image_id: BENCH_IMAGE_ID.to_string(),
                volume_key: entry.volume_key.clone(),
                vol_id: entry.vol_id,
                source_size: walked.source_volume_size,
                fingerprint: fingerprint.clone(),
                index_file: String::new(),
                built_at,
                entry_count: walked.entry_count,
                truncated: walked.truncated,
            },
        )?;
        if published == VolumePublish::Discarded {
            println!("index:   {} superseded", entry.volume_key);
            continue;
        }
        println!(
            "index:   {} ({:?}) {} rows in {:.1}s",
            entry.volume_key,
            entry.kind,
            walked.entry_count,
            started.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

/// Times the listing of each volume's scannable files (what the engine's
/// `resolve_sources` reads) and prints its first rows: the order of the rows
/// decides how local the reads of a scan are.
fn explain_sources(volumes: &[IndexedVolume]) -> anyhow::Result<()> {
    for volume in volumes {
        let index = volume_index::open(&volume.index)?;
        let started = Instant::now();
        let mut rows = 0usize;
        let mut first: Vec<(String, String)> = Vec::new();
        // The visitor never breaks, so every file is seen.
        let _complete = volume_index::visit_files(&index, None, &mut |file| {
            if first.len() < 8 {
                first.push((file.nid.to_string(), file.path.to_string()));
            }
            rows += 1;
            Ok(ControlFlow::Continue(()))
        })?;
        println!(
            "explain: {} {rows} rows in {:.2}s; first rows:",
            volume.volume_key,
            started.elapsed().as_secs_f64()
        );
        for (nid, path) in &first {
            println!("  {nid}  {path}");
        }
    }
    Ok(())
}

/// The SHA-256 of one file through each read path: streamed whole,
/// `read_file_range` in 1 MiB pieces, `stream_file_range` in odd pieces
/// (3 MiB + 17 bytes) from start to end, and the in-place reader
/// (`with_range_reader`) in pieces of 1 MiB + 13 bytes into a buffer filled
/// with 0xA5 beforehand, so a hole the reader fails to zero shows up. A node
/// without an in-place reader repeats the first digest as the fourth.
fn ranged_read_digests(
    session: &mut FsSession<'_>,
    node_id: &str,
    size: u64,
) -> anyhow::Result<[String; 4]> {
    use sha2::Digest as _;
    let mut streamed = sha2::Sha256::new();
    session.stream_file(node_id, 4 * 1024 * 1024, |chunk| {
        streamed.update(chunk);
        Ok(())
    })?;
    let mut ranged = sha2::Sha256::new();
    let mut offset = 0u64;
    while offset < size {
        let bytes = session.read_file_range(node_id, offset, 1024 * 1024)?;
        if bytes.is_empty() {
            break;
        }
        offset += bytes.len() as u64;
        ranged.update(&bytes);
    }
    let mut odd = sha2::Sha256::new();
    session.stream_file_range(node_id, 0, size, 3 * 1024 * 1024 + 17, |chunk| {
        odd.update(chunk);
        Ok(())
    })?;
    let streamed = hex::encode(streamed.finalize());
    let mut buffer = vec![0xA5u8; 1024 * 1024 + 13];
    let in_place = session.with_range_reader(node_id, |read_at| -> anyhow::Result<String> {
        let mut digest = sha2::Sha256::new();
        let mut offset = 0u64;
        loop {
            buffer.fill(0xA5);
            let read = read_at(offset, &mut buffer)?;
            digest.update(&buffer[..read]);
            offset += read as u64;
            if read < buffer.len() {
                return Ok(hex::encode(digest.finalize()));
            }
        }
    })?;
    let in_place = match in_place {
        Some(digest) => digest?,
        None => streamed.clone(),
    };
    Ok([
        streamed,
        hex::encode(ranged.finalize()),
        hex::encode(odd.finalize()),
        in_place,
    ])
}

fn verify_ranged_reads(
    image: &Arc<EvidenceSession>,
    volumes: &[IndexedVolume],
    sample: usize,
    max_bytes: u64,
) -> anyhow::Result<()> {
    let mut files: Vec<(String, String, u64)> = Vec::new();
    for volume in volumes {
        let index = volume_index::open(&volume.index)?;
        // The visitor never breaks, so every file is seen.
        let _complete = volume_index::visit_files(&index, None, &mut |file| {
            if file.size > 0 {
                files.push((file.nid.to_string(), file.path.to_string(), file.size));
            }
            Ok(ControlFlow::Continue(()))
        })?;
    }
    let stride = (files.len() / sample.max(1)).max(1);
    let picked: Vec<&(String, String, u64)> = files
        .iter()
        .enumerate()
        .filter(|(index, (_, _, size))| {
            *size <= max_bytes && (index % stride == 0 || *size >= 128 * 1024 * 1024)
        })
        .map(|(_, file)| file)
        .collect();
    println!("verify:  {} of {} files", picked.len(), files.len());
    let started = Instant::now();
    let mut session = FsSession::new(image);
    let mut mismatches = 0usize;
    let mut failures = 0usize;
    let mut bytes = 0u64;
    for (node_id, path, size) in picked {
        match ranged_read_digests(&mut session, node_id, *size) {
            Ok([streamed, ranged, odd, in_place]) => {
                bytes += size;
                if streamed != ranged || streamed != odd || streamed != in_place {
                    mismatches += 1;
                    println!("  MISMATCH {node_id} {path} ({size} bytes)");
                }
            }
            Err(err) => {
                failures += 1;
                println!("  read failed {node_id} {path}: {err:#}");
            }
        }
    }
    println!(
        "verify:  {:.2} GiB compared in {:.1}s, {mismatches} mismatches, {failures} read failures",
        bytes as f64 / 1_073_741_824.0,
        started.elapsed().as_secs_f64()
    );
    if mismatches > 0 {
        anyhow::bail!("{mismatches} files differ between streamed and ranged reads");
    }
    Ok(())
}

/// Read back and decode each hit window, starting 64 bytes before the hit and reading `len + 192`
/// bytes. The stored context should be a prefix of the decoded text. Context is capped by line
/// count, so truncation ends at a newline.
fn check_contexts(
    image: &Arc<EvidenceSession>,
    case_dir: &Path,
    search_id: &str,
) -> anyhow::Result<()> {
    use lovelycarve_lib::core::search::global_search_store::{
        GlobalSearchDistinct, GlobalSearchPageQuery,
    };
    use lovelycarve_lib::core::search::keyword::keyword_search::SearchEncoding;
    let started = Instant::now();
    let mut session = FsSession::new(image);
    let mut after_seq: Option<u64> = None;
    let mut checked = 0u64;
    let mut mismatches = 0u64;
    let mut full_match: std::collections::HashMap<String, Option<regex::Regex>> =
        std::collections::HashMap::new();
    loop {
        let page = global_search_store::page(
            case_dir,
            BENCH_IMAGE_ID,
            &GlobalSearchPageQuery {
                search_id: search_id.to_string(),
                skip: 0,
                limit: 2000,
                keyword: None,
                distinct: GlobalSearchDistinct::None,
                after_seq,
            },
        )?;
        let Some(last) = page.items.last() else {
            break;
        };
        after_seq = Some(last.hit_seq);
        for hit in &page.items {
            let start = hit.file_offset.saturating_sub(64);
            let raw = session.read_file_range(&hit.node_id, start, hit.match_len as usize + 192)?;
            let encoding = SearchEncoding::from_label(&hit.encoding)
                .with_context(|| format!("unknown encoding {}", hit.encoding))?;
            let decoded = encoding.decode_to_string(&raw);
            let consistent = decoded.starts_with(&hit.context_full)
                && (decoded.len() == hit.context_full.len()
                    || decoded[hit.context_full.len()..].starts_with('\n'));
            // Decode the hit bytes using the recorded encoding. They should equal the keyword with
            // case ignored, or match the regex over the entire interval.
            let matched_start = (hit.file_offset - start) as usize;
            let matched = raw
                .get(matched_start..matched_start + hit.match_len as usize)
                .map(|bytes| encoding.decode_to_string(bytes))
                .is_some_and(|text| match hit.pattern_kind.as_str() {
                    "regex" => full_match
                        .entry(hit.pattern.clone())
                        .or_insert_with(|| {
                            regex::Regex::new(&format!("(?i)(?s)^(?:{})$", hit.pattern)).ok()
                        })
                        .as_ref()
                        .is_some_and(|re| re.is_match(&text)),
                    _ => text.to_lowercase() == hit.pattern.to_lowercase(),
                });
            if !matched {
                mismatches += 1;
                if mismatches <= 5 {
                    println!(
                        "  OFFSET MISMATCH {} @{:#x} len {} ({}): {:?}",
                        hit.file_path, hit.file_offset, hit.match_len, hit.encoding, hit.pattern
                    );
                }
            }
            if !consistent {
                mismatches += 1;
                if mismatches <= 5 {
                    println!(
                        "  CONTEXT MISMATCH {} @{:#x}: stored {:?} vs reread {:?}",
                        hit.file_path, hit.file_offset, hit.context_full, decoded
                    );
                }
            }
            checked += 1;
        }
    }
    println!(
        "context: {checked} records re-read in {:.1}s, {mismatches} mismatches",
        started.elapsed().as_secs_f64()
    );
    if mismatches > 0 {
        anyhow::bail!("{mismatches} stored contexts differ from re-read bytes");
    }
    Ok(())
}

fn result_digest(case_dir: &Path, search_id: &str) -> anyhow::Result<()> {
    use global_search_store::{GlobalSearchDistinct, GlobalSearchPageQuery};
    use sha2::Digest as _;

    let mut records = Vec::new();
    let mut after_seq = None;
    loop {
        let page = global_search_store::page(
            case_dir,
            BENCH_IMAGE_ID,
            &GlobalSearchPageQuery {
                search_id: search_id.to_string(),
                skip: 0,
                limit: 2000,
                keyword: None,
                distinct: GlobalSearchDistinct::None,
                after_seq,
            },
        )?;
        let Some(last) = page.items.last() else {
            break;
        };
        after_seq = Some(last.hit_seq);
        for mut record in page.items {
            record.hit_seq = 0;
            records.push(serde_json::to_vec(&record)?);
        }
    }
    records.sort();
    let mut hash = sha2::Sha256::new();
    for record in &records {
        hash.update((record.len() as u64).to_le_bytes());
        hash.update(record);
    }
    println!(
        "digest:  {} records {}",
        records.len(),
        hex::encode(hash.finalize())
    );
    Ok(())
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    let args = parse_args()?;
    let case_dir = args.work_dir.join("case");

    // The snapshot header stores the image ID and imports verify it against the index source. A
    // fixed ID lets repeat runs reuse the index.
    let image = Arc::new(EvidenceSession::open_with_id(
        BENCH_IMAGE_ID.to_string(),
        &args.image,
    )?);
    println!(
        "image:   {} ({:?}, {} bytes)",
        args.image,
        image.info().source_format,
        image.info().size_bytes
    );
    let mut case = open_bench_case(&case_dir, &image)?;
    ensure_index(&image, &mut case, args.rebuild)?;
    let volumes = case_ledger_volumes::indexed_volumes(&case_dir, BENCH_IMAGE_ID)?;
    if args.explain {
        explain_sources(&volumes)?;
    }
    if args.verify > 0 {
        return verify_ranged_reads(&image, &volumes, args.verify, args.verify_max_bytes);
    }

    let options = GlobalSearchOptions {
        keys: args.keys.clone(),
        regexes: args.regexes.clone(),
        codepages: args.codepages.clone(),
        match_case: args.match_case,
        search_deleted: args.search_deleted,
        search_empty_space: false,
        calc_hash: args.calc_hash,
        scope: GlobalSearchScope {
            partitions: args.partitions.clone(),
            tags: Vec::new(),
            tree_nodes: Vec::new(),
        },
        per_file_cap: args.per_file_cap,
        stop_after_first: args.stop_after_first,
        global_cap: args.global_cap,
    };
    let encodings = global_search::resolve_encodings(&options.codepages)?;
    let matchers = MatcherSet::build_plan(&args.keys, &args.regexes, args.match_case, &encodings)
        .map_err(|err| anyhow::anyhow!(err))?;
    let mut patterns = args.keys.clone();
    patterns.extend(args.regexes.iter().cloned());
    println!(
        "search:  keys={:?} regexes={:?} codepages={:?} match_case={} per_file_cap={} global_cap={} calc_hash={}",
        args.keys,
        args.regexes,
        args.codepages,
        args.match_case,
        args.per_file_cap,
        args.global_cap,
        args.calc_hash
    );

    for run in 0..args.repeat {
        let search_id = format!("bench-{}-{run}", std::process::id());
        let cancel = CancellationToken::new();
        let started = Instant::now();
        let last_report = Mutex::new(Instant::now());
        let on_progress = |done: u64, total: u64, hits: u64, matched: u64| {
            let Ok(mut last) = last_report.lock() else {
                return;
            };
            if last.elapsed().as_secs_f64() >= 5.0 {
                *last = Instant::now();
                eprintln!(
                    "  .. {:>6.1}s {done}/{total} files, {hits} hits in {matched} files",
                    started.elapsed().as_secs_f64()
                );
            }
        };
        let params = GlobalSearchParams {
            image: &image,
            case_dir: &case_dir,
            image_id: BENCH_IMAGE_ID,
            search_id: &search_id,
            options: &options,
            patterns: &patterns,
            keyword_count: args.keys.len(),
            matchers: &matchers,
            cancel_flag: &cancel,
            on_progress: &on_progress,
            tuning: ScanTuning {
                workers: args.workers,
                readers: args.readers,
            },
        };
        let summary = global_search::run_global_search(&params)?;
        let elapsed = started.elapsed();
        println!(
            "run {run}: {:.2}s status={} files={}/{} matched_files={} matches={} records={} read_errors={} truncated={}",
            elapsed.as_secs_f64(),
            summary.status,
            summary.files_scanned,
            summary.files_total,
            summary.matched_file_count,
            summary.total_matches,
            summary.record_count,
            summary.read_errors,
            summary.truncated
        );
        if args.check_context {
            check_contexts(&image, &case_dir, &search_id)?;
        }
        if args.result_digest {
            result_digest(&case_dir, &search_id)?;
        }
        global_search_store::delete(&case_dir, BENCH_IMAGE_ID, &search_id)?;
    }
    Ok(())
}
