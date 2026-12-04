//! Size and speed of the stores in a case directory.
//!
//! ```text
//! just run-example-fast benchmark_case_stores timeline <image> <case dir> [--rounds N] [--repeat N]
//! just run-example-fast benchmark_case_stores search [--rows N] [--repeat N]
//! just run-example-fast benchmark_case_stores facts [--rows N] [--repeat N]
//! just run-example-fast benchmark_case_stores records [--rows N] [--repeat N]
//! ```
//!
//! `timeline` keeps a case in `<case dir>`: the first run indexes every
//! volume of the image into it, later runs reuse those indexes. Each round
//! rebuilds the evidence's timeline, as the timeline task does. The other
//! modes fill one evidence store of a scratch case with generated rows, in
//! the batches the application writes. Every mode prints one JSON report:
//! rows, write time, the bytes the store takes on disk and the time of a set
//! of reads (first call and median of `--repeat` calls).

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::analysis::identify::magika_ident::TypeIdentReport;
use lovelycarve_lib::core::analysis::results::record_query::{
    self, ColumnFilter, ColumnValuesQuery, RecordsQuery,
};
use lovelycarve_lib::core::analysis::results::record_store::{
    self, NewRun, RecordWriter, RunCompletion, RunTarget,
};
use lovelycarve_lib::core::casework::case::{
    create_case, open_case, CaseState, CreateCaseOptions, EvidenceRef, VolumePublish,
};
use lovelycarve_lib::core::casework::case_ledger;
use lovelycarve_lib::core::casework::case_ledger_volumes::VolumePublication;
use lovelycarve_lib::core::casework::case_paths::{self, EvidenceDb};
use lovelycarve_lib::core::casework::facts_store::{self, StoredDigest};
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::DEFAULT_MAX_SNAPSHOT_ENTRIES;
use lovelycarve_lib::core::catalog::volume_index::{self, IndexSource};
use lovelycarve_lib::core::evidence::image::{ImageFormat, ReadFaultReport};
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::fs_all::FsAll;
use lovelycarve_lib::core::search::global_search_store::{
    self, GlobalSearchDistinct, GlobalSearchHit, GlobalSearchMeta, GlobalSearchPageQuery, HitWriter,
};
use lovelycarve_lib::core::timeline::timeline_project;
use lovelycarve_lib::core::timeline::timeline_store::{
    TimelinePageQuery, TimelineQuery, TimelineTypePair, TimelineUnit,
};
use lovelycarve_plugin::{protocol::WireRecord, FieldKind, FieldSchema, RecordSchema, Value};
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// The evidence id of the scratch cases.
const SCRATCH_EVIDENCE: &str = "bench-evidence";

fn main() -> anyhow::Result<()> {
    let config = Config::parse(std::env::args().skip(1))?;
    let mut report = match &config.mode {
        Mode::Timeline { image, case_dir } => {
            bench_timeline(image, case_dir, config.rounds, config.repeat)?
        }
        Mode::Search => with_scratch(&config, bench_search)?,
        Mode::Facts => with_scratch(&config, bench_facts)?,
        Mode::Records => with_scratch(&config, bench_records)?,
    };
    if let Some(object) = report.as_object_mut() {
        object.insert(
            "peak_rss_mib".to_owned(),
            json!(peak_rss_bytes().map(mebibytes)),
        );
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

// ----- configuration -------------------------------------------------------

enum Mode {
    Timeline { image: PathBuf, case_dir: PathBuf },
    Search,
    Facts,
    Records,
}

struct Config {
    mode: Mode,
    rows: Option<usize>,
    rounds: usize,
    repeat: usize,
    work_dir: Option<PathBuf>,
}

impl Config {
    fn parse(mut args: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let usage = "usage: benchmark_case_stores timeline <image> <case dir> | search | facts | \
                     records [--rows N] [--rounds N] [--repeat N] [--work-dir DIR]";
        let mode = match args.next().as_deref() {
            Some("timeline") => {
                let image = args.next().context(usage)?;
                let case_dir = args.next().context(usage)?;
                Mode::Timeline {
                    image: image.into(),
                    case_dir: case_dir.into(),
                }
            }
            Some("search") => Mode::Search,
            Some("facts") => Mode::Facts,
            Some("records") => Mode::Records,
            _ => anyhow::bail!(usage),
        };
        let mut config = Self {
            mode,
            rows: None,
            rounds: 1,
            repeat: 5,
            work_dir: None,
        };
        while let Some(flag) = args.next() {
            let value = args
                .next()
                .with_context(|| format!("{flag} needs a value"))?;
            match flag.as_str() {
                "--rows" => config.rows = Some(value.parse()?),
                "--rounds" => config.rounds = value.parse::<usize>()?.max(1),
                "--repeat" => config.repeat = value.parse::<usize>()?.max(1),
                "--work-dir" => config.work_dir = Some(value.into()),
                other => anyhow::bail!("unknown flag {other}; {usage}"),
            }
        }
        Ok(config)
    }
}

/// Runs `bench` in a scratch case directory: `--work-dir` (emptied first) or
/// a temporary directory.
fn with_scratch(
    config: &Config,
    bench: fn(&Path, Option<usize>, usize) -> anyhow::Result<serde_json::Value>,
) -> anyhow::Result<serde_json::Value> {
    match &config.work_dir {
        Some(dir) => {
            if dir.exists() {
                std::fs::remove_dir_all(dir)
                    .with_context(|| format!("empty work directory {}", dir.display()))?;
            }
            std::fs::create_dir_all(dir)?;
            bench(dir, config.rows, config.repeat)
        }
        None => {
            let scratch = tempfile::tempdir().context("create scratch directory")?;
            bench(scratch.path(), config.rows, config.repeat)
        }
    }
}

// ----- measuring -------------------------------------------------------------

fn millis(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

fn mebibytes(bytes: u64) -> f64 {
    (bytes as f64 / 1024.0 / 1024.0 * 100.0).round() / 100.0
}

#[derive(Serialize)]
struct Timing {
    first_ms: f64,
    median_ms: f64,
}

/// Calls `read` `repeat` times; the timing of the first call and the median,
/// and what the last call returned.
fn time<T>(
    repeat: usize,
    mut read: impl FnMut() -> anyhow::Result<T>,
) -> anyhow::Result<(Timing, T)> {
    let mut samples = Vec::with_capacity(repeat);
    let mut last = None;
    for _ in 0..repeat {
        let started = Instant::now();
        last = Some(read()?);
        samples.push(millis(started));
    }
    let first_ms = samples[0];
    samples.sort_by(f64::total_cmp);
    let median_ms = samples[samples.len() / 2];
    Ok((
        Timing {
            first_ms,
            median_ms,
        },
        last.context("no call made")?,
    ))
}

/// Bytes on disk of `paths`: files, and every file below directories.
fn disk_bytes(paths: &[PathBuf]) -> u64 {
    fn walk(path: &Path) -> u64 {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(meta) if meta.is_dir() => std::fs::read_dir(path)
                .map(|entries| entries.flatten().map(|entry| walk(&entry.path())).sum())
                .unwrap_or(0),
            _ => 0,
        }
    }
    paths.iter().map(|path| walk(path)).sum()
}

/// A database file with its `-wal` and `-shm` sidecars.
fn database_files(path: &Path) -> Vec<PathBuf> {
    ["", "-wal", "-shm"]
        .iter()
        .map(|suffix| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        })
        .collect()
}

fn store_report(files: &[PathBuf], rows: u64) -> serde_json::Value {
    let bytes = disk_bytes(files);
    json!({
        "bytes": bytes,
        "mib": mebibytes(bytes),
        "bytes_per_row": if rows == 0 { 0.0 } else { (bytes as f64 / rows as f64).round() },
    })
}

/// A small deterministic generator for the synthetic rows.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }
}

const WORDS: [&str; 24] = [
    "system", "windows", "config", "user", "password", "update", "service", "network", "driver",
    "cache", "profile", "session", "account", "backup", "report", "manifest", "registry",
    "security", "policy", "temp", "local", "program", "data", "module",
];

fn sentence(random: &mut Lcg, chars: usize) -> String {
    let mut text = String::with_capacity(chars + 16);
    while text.len() < chars {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(WORDS[random.below(WORDS.len() as u64) as usize]);
    }
    text.truncate(chars);
    text
}

fn hex(random: &mut Lcg, digits: usize) -> String {
    let mut text = String::with_capacity(digits);
    while text.len() < digits {
        text.push_str(&format!("{:08x}", random.next() as u32));
    }
    text.truncate(digits);
    text
}

// ----- timeline ----------------------------------------------------------------

/// The case in `case_dir` with `image` as its evidence and every volume of
/// the image indexed: created and indexed on the first run, reopened after.
fn prepare_case(
    case_dir: &Path,
    image: &Arc<EvidenceSession>,
    image_path: &Path,
) -> anyhow::Result<(CaseState, f64)> {
    let mut case = if case_paths::ledger_path(case_dir).is_file() {
        open_case(case_dir)?
    } else {
        create_case(
            case_dir,
            CreateCaseOptions {
                name: "benchmark".to_owned(),
                ..CreateCaseOptions::default()
            },
        )?
    };
    if !case.has_evidence(&image.id) {
        case.register_evidence(&EvidenceRef {
            image_id: image.id.to_string(),
            path: image_path.display().to_string(),
            source_format: ImageFormat::Raw,
            size_bytes: 0,
            added_at: case_ledger::now(),
            platform: None,
            manual_platform: None,
            evidence_type: None,
            parent_image_id: None,
        })?;
    }
    let started = Instant::now();
    let fingerprint = image.evidence_fingerprint();
    let cancel = CancellationToken::new();
    for entry in FsAll::for_image(image).entries() {
        let volume_key = entry.volume_key.to_string();
        if volume_key.starts_with("lvm:") || case.volume(&image.id, &volume_key).is_some() {
            continue;
        }
        let built_at = case_ledger::now();
        let walked = match volume_index::walk_volume_index(
            image,
            &IndexSource {
                image_id: &image.id,
                volume_key: &volume_key,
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
            Err(error) => {
                eprintln!("skipping volume {volume_key}: {error:#}");
                continue;
            }
        };
        let staged = volume_index::staged_index_path(&case.staging_dir(), &volume_key);
        std::fs::create_dir_all(case.staging_dir())?;
        volume_index::write_verified(&walked.built, &staged)?;
        let publication = VolumePublication {
            image_id: image.id.to_string(),
            volume_key: volume_key.clone(),
            vol_id: entry.vol_id,
            source_size: walked.source_volume_size,
            fingerprint: fingerprint.clone(),
            index_file: String::new(),
            built_at,
            entry_count: walked.entry_count,
            truncated: walked.truncated,
        };
        if let VolumePublish::Discarded = case.publish_volume(&staged, publication)? {
            anyhow::bail!("volume {volume_key} was not published");
        }
    }
    Ok((case, millis(started)))
}

fn bench_timeline(
    image_path: &Path,
    case_dir: &Path,
    rounds: usize,
    repeat: usize,
) -> anyhow::Result<serde_json::Value> {
    // A fixed id: the case made on the first run names the evidence by it.
    let image = Arc::new(
        EvidenceSession::open_with_id("bench-timeline", image_path)
            .with_context(|| format!("open image {}", image_path.display()))?,
    );
    let (case, indexing_ms) = prepare_case(case_dir, &image, image_path)?;
    let volumes: Vec<serde_json::Value> = case
        .volumes()
        .iter()
        .map(|record| json!({"volume": record.volume_key, "entries": record.entry_count}))
        .collect();
    let image_id = image.id.to_string();
    let cancel = CancellationToken::new();

    let mut builds = Vec::new();
    for _ in 0..rounds {
        let started = Instant::now();
        let summary =
            timeline_project::run_rebuild_with_image(case_dir, &image, &cancel, &|_, _, _| {})?;
        builds.push(json!({
            "ms": millis(started),
            "status": summary.status,
            "file_rows": summary.file_rows,
            "event_rows": summary.event_rows,
            "skipped_invalid_time": summary.skipped_invalid_time,
        }));
    }
    let rows = timeline::record_count(case_dir, &image_id)?;
    let size = store_report(&timeline::files(case_dir, &image_id), rows);

    let mut reads = serde_json::Map::new();
    let mut record = |name: &str, timing: Timing, result: serde_json::Value| {
        reads.insert(name.to_owned(), json!({"timing": timing, "result": result}));
    };
    let (timing, status) = time(repeat, || timeline::status(case_dir, &image_id))?;
    record("status", timing, status);
    let (timing, types) = time(repeat, || timeline::types(case_dir, &image_id))?;
    record("types", timing, json!(types.len()));
    let (timing, range) = time(repeat, || timeline::range(case_dir, &image_id))?;
    record("range", timing, json!(range));

    let base = TimelineQuery::default();
    let year = TimelineQuery {
        time_unit: TimelineUnit::Year,
        ..base.clone()
    };
    let (timing, buckets) = time(repeat, || timeline::buckets(case_dir, &image_id, &year))?;
    record("buckets_year", timing, json!(buckets.len()));
    let day = TimelineQuery {
        time_unit: TimelineUnit::Day,
        time_zone_hours: 8,
        ..base.clone()
    };
    let (timing, buckets) = time(repeat, || timeline::buckets(case_dir, &image_id, &day))?;
    record("buckets_day_utc8", timing, json!(buckets.len()));
    let text = TimelineQuery {
        time_unit: TimelineUnit::Month,
        text: Some("Windows".to_owned()),
        ..base.clone()
    };
    let (timing, buckets) = time(repeat, || timeline::buckets(case_dir, &image_id, &text))?;
    record("buckets_month_text", timing, json!(buckets.len()));
    let busiest_year = range.map(|(_, end)| end - 365 * 86_400);
    let hour = TimelineQuery {
        time_unit: TimelineUnit::Hour,
        start: busiest_year,
        end: range.map(|(_, end)| end),
        ..base.clone()
    };
    let (timing, buckets) = time(repeat, || timeline::buckets(case_dir, &image_id, &hour))?;
    record("buckets_hour_last_year", timing, json!(buckets.len()));

    let page = |query: &TimelineQuery, skip: u64, ascending: bool| TimelinePageQuery {
        query: query.clone(),
        skip,
        limit: 200,
        ascending,
    };
    let (timing, first) = time(repeat, || {
        timeline::page(case_dir, &image_id, &page(&base, 0, false))
    })?;
    let total = first.0;
    record("page_first_desc", timing, json!(first));
    let (timing, middle) = time(repeat, || {
        timeline::page(case_dir, &image_id, &page(&base, total / 2, true))
    })?;
    record("page_middle_asc", timing, json!(middle));
    let (timing, last) = time(repeat, || {
        timeline::page(
            case_dir,
            &image_id,
            &page(&base, total.saturating_sub(200), false),
        )
    })?;
    record("page_last_desc", timing, json!(last));
    let system32 = TimelineQuery {
        text: Some("system32".to_owned()),
        ..base.clone()
    };
    let (timing, found) = time(repeat, || {
        timeline::page(case_dir, &image_id, &page(&system32, 0, false))
    })?;
    record("page_text_desc", timing, json!(found));
    let largest = case
        .volumes()
        .iter()
        .max_by_key(|record| record.entry_count)
        .map(|record| record.volume_key.clone())
        .unwrap_or_default();
    let pair = TimelineQuery {
        pairs: vec![TimelineTypePair {
            from_app: largest,
            data_type: 1,
        }],
        ..base.clone()
    };
    let (timing, found) = time(repeat, || {
        timeline::page(case_dir, &image_id, &page(&pair, 1000, false))
    })?;
    record("page_pair_skip1000", timing, json!(found));
    let deleted = TimelineQuery {
        show_delete: true,
        ..base.clone()
    };
    let (timing, found) = time(repeat, || {
        timeline::page(case_dir, &image_id, &page(&deleted, 0, false))
    })?;
    record("page_with_deleted", timing, json!(found));

    let export_dir = tempfile::tempdir()?;
    let mut exports = 0;
    let (timing, exported) = time(repeat.min(3), || {
        exports += 1;
        let path = export_dir.path().join(format!("export-{exports}.csv"));
        let mut out = std::io::BufWriter::new(std::fs::File::create_new(&path)?);
        let rows = timeline::export(case_dir, &image_id, &deleted, &mut |line| {
            out.write_all(line.as_bytes())?;
            Ok(())
        })?;
        out.flush()?;
        Ok(rows)
    })?;
    record("export_all", timing, json!(exported));
    drop(case);

    Ok(json!({
        "store": "timeline",
        "image": image_path.display().to_string(),
        "volumes": volumes,
        "indexing_ms": indexing_ms,
        "rows": rows,
        "builds": builds,
        "size": size,
        "reads": reads,
    }))
}

/// The timeline store as the commands use it: every call opens what it
/// reads, as one IPC call does.
mod timeline {
    use std::path::{Path, PathBuf};

    use lovelycarve_lib::core::casework::case_paths::{self, EvidenceDb};
    use lovelycarve_lib::core::timeline::timeline_project::compute_status;
    use lovelycarve_lib::core::timeline::timeline_store::{
        TimelineBucket, TimelinePageQuery, TimelineQuery, TimelineTypeGroup, TimelineView,
    };
    use serde_json::json;

    /// The manifest with its sidecars, and the segment directory.
    pub fn files(case_dir: &Path, image_id: &str) -> Vec<PathBuf> {
        let mut files = super::database_files(&case_paths::evidence_db_path(
            case_dir,
            image_id,
            EvidenceDb::Timeline,
        ));
        files.push(case_paths::timeline_dir(case_dir, image_id));
        files
    }

    pub fn record_count(case_dir: &Path, image_id: &str) -> anyhow::Result<u64> {
        Ok(compute_status(case_dir, image_id, false)?.record_count)
    }

    pub fn status(case_dir: &Path, image_id: &str) -> anyhow::Result<serde_json::Value> {
        let status = compute_status(case_dir, image_id, false)?;
        Ok(json!({"status": status.status, "rows": status.record_count}))
    }

    pub fn types(case_dir: &Path, image_id: &str) -> anyhow::Result<Vec<TimelineTypeGroup>> {
        match TimelineView::open(case_dir, image_id)? {
            Some(view) => view.types(),
            None => Ok(Vec::new()),
        }
    }

    pub fn range(case_dir: &Path, image_id: &str) -> anyhow::Result<Option<(i64, i64)>> {
        match TimelineView::open(case_dir, image_id)? {
            Some(view) => view.time_range(),
            None => Ok(None),
        }
    }

    pub fn buckets(
        case_dir: &Path,
        image_id: &str,
        query: &TimelineQuery,
    ) -> anyhow::Result<Vec<TimelineBucket>> {
        match TimelineView::open(case_dir, image_id)? {
            Some(view) => view.count_buckets(query, None, 0),
            None => Ok(Vec::new()),
        }
    }

    /// The total and the time of the first row.
    pub fn page(
        case_dir: &Path,
        image_id: &str,
        query: &TimelinePageQuery,
    ) -> anyhow::Result<(u64, Option<i64>, usize)> {
        let Some(view) = TimelineView::open(case_dir, image_id)? else {
            return Ok((0, None, 0));
        };
        let page = view.page(image_id, query)?;
        Ok((
            page.total,
            page.items.first().map(|row| row.tl_time),
            page.items.len(),
        ))
    }

    pub fn export(
        case_dir: &Path,
        image_id: &str,
        query: &TimelineQuery,
        sink: &mut dyn FnMut(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        let Some(view) = TimelineView::open(case_dir, image_id)? else {
            return Ok(0);
        };
        let mut line = String::new();
        view.export_rows(image_id, query, |row| {
            line.clear();
            line.push_str(&format!(
                "{},{},{},{},{},{}\r\n",
                row.tl_time, row.data_type, row.content, row.tl_flag, row.from_app, row.deleted
            ));
            sink(&line)
        })
    }
}

// ----- global search hits ----------------------------------------------------------

/// Hits generated per file.
const HITS_PER_FILE: u64 = 5;

/// The node id of hit file `file`.
fn hit_node(file: u64) -> String {
    format!("ntfs:part:2:{}", 100_000 + file)
}

fn bench_search(
    case_dir: &Path,
    rows: Option<usize>,
    repeat: usize,
) -> anyhow::Result<serde_json::Value> {
    // The default global cap of a search.
    let rows = rows.unwrap_or(200_000);
    let search_id = "search-1";
    let meta = GlobalSearchMeta {
        search_id: search_id.to_owned(),
        image_id: SCRATCH_EVIDENCE.to_owned(),
        keywords: vec!["password".to_owned()],
        regexes: Vec::new(),
        codepages: vec!["UTF-8".to_owned()],
        match_case: false,
        search_deleted: true,
        search_empty_space: false,
        calc_hash: false,
        scope_json: "{}".to_owned(),
        status: "running".to_owned(),
        error: None,
        started_ms: 1,
        finished_ms: None,
        files_total: rows as u64,
        files_scanned: 0,
        matched_file_count: 0,
        total_matches: 0,
        record_count: 0,
        read_errors: 0,
        truncated: false,
        unindexed: Vec::new(),
    };
    global_search_store::create_running(case_dir, &meta)?;
    let mut random = Lcg(7);
    let started = Instant::now();
    let mut writer = HitWriter::open(case_dir, SCRATCH_EVIDENCE, search_id)?;
    let mut batch = Vec::with_capacity(500);
    let mut file_path = String::new();
    let mut file_size = 0;
    for seq in 0..rows as u64 {
        // About five hits per file, as a dense keyword gives.
        let file = seq / HITS_PER_FILE;
        let name = format!("{}_{file}.dat", WORDS[(file % 24) as usize]);
        if seq % HITS_PER_FILE == 0 {
            let directory = sentence(&mut random, 60).replace(' ', "/");
            file_path = format!("part:2:/{directory}/{name}");
            file_size = 4096 + random.below(1 << 20);
        }
        let context = format!(
            "{} password {}",
            sentence(&mut random, 70),
            sentence(&mut random, 110)
        );
        batch.push(GlobalSearchHit {
            hit_seq: seq + 1,
            node_id: hit_node(file),
            volume_key: "part:2".to_owned(),
            file_path: file_path.clone(),
            file_name: name,
            file_size,
            file_offset: random.below(1 << 20),
            match_len: 8,
            encoding: "UTF-8".to_owned(),
            pattern: "password".to_owned(),
            pattern_kind: "keyword".to_owned(),
            match_count: 5,
            context_preview: context.chars().take(180).collect(),
            context_full: context,
            md5: String::new(),
            sha256: String::new(),
            source_kind: "file".to_owned(),
        });
        if batch.len() == 500 {
            writer.append(&batch)?;
            batch.clear();
        }
    }
    writer.append(&batch)?;
    drop(writer);
    let write_ms = millis(started);
    let finished = Instant::now();
    global_search_store::finish(
        case_dir,
        &GlobalSearchMeta {
            status: "success".to_owned(),
            finished_ms: Some(2),
            ..meta
        },
    )?;
    let finish_ms = millis(finished);
    let mut files = database_files(&case_paths::evidence_db_path(
        case_dir,
        SCRATCH_EVIDENCE,
        EvidenceDb::Search,
    ));
    files.push(case_paths::evidence_dir(case_dir, SCRATCH_EVIDENCE).join("search"));
    let size = store_report(&files, rows as u64);

    let query = |skip: u64, keyword: Option<&str>, distinct, after_seq| GlobalSearchPageQuery {
        search_id: search_id.to_owned(),
        skip,
        limit: 200,
        keyword: keyword.map(str::to_owned),
        distinct,
        after_seq,
    };
    let mut reads = serde_json::Map::new();
    let cases = [
        (
            "page_first",
            query(0, None, GlobalSearchDistinct::None, None),
        ),
        (
            "page_middle",
            query(rows as u64 / 2, None, GlobalSearchDistinct::None, None),
        ),
        (
            "page_keyword",
            query(0, Some("registry/policy"), GlobalSearchDistinct::None, None),
        ),
        (
            "page_after_seq",
            query(
                0,
                None,
                GlobalSearchDistinct::None,
                Some(rows.saturating_sub(1000) as u64),
            ),
        ),
        (
            "page_distinct_file",
            query(0, None, GlobalSearchDistinct::File, None),
        ),
        (
            "page_distinct_sha256",
            query(0, None, GlobalSearchDistinct::Sha256, None),
        ),
    ];
    for (name, page_query) in cases {
        let (timing, page) = time(repeat, || {
            global_search_store::page(case_dir, SCRATCH_EVIDENCE, &page_query)
        })?;
        reads.insert(
            name.to_owned(),
            json!({"timing": timing, "result": {"total": page.total, "items": page.items.len()}}),
        );
    }
    let (timing, exported) = time(repeat.min(3), || {
        let mut count = 0u64;
        global_search_store::export_rows(
            case_dir,
            SCRATCH_EVIDENCE,
            &query(0, None, GlobalSearchDistinct::None, None),
            |_| {
                count += 1;
                Ok(())
            },
        )?;
        Ok(count)
    })?;
    reads.insert(
        "export_all".to_owned(),
        json!({"timing": timing, "result": exported}),
    );

    // An MD5 of every hit file, as the MD5 pass of hash deduplication stores them: pages read them
    // apart until they are merged into the hits.
    let digests: Vec<(String, String, String)> = (0..(rows as u64).div_ceil(HITS_PER_FILE))
        .map(|file| (hit_node(file), hex(&mut random, 32), String::new()))
        .collect();
    let stored = Instant::now();
    let mut writer = HitWriter::open(case_dir, SCRATCH_EVIDENCE, search_id)?;
    for batch in digests.chunks(1000) {
        writer.set_source_hashes(batch)?;
    }
    drop(writer);
    let mut digest_report = serde_json::Map::new();
    digest_report.insert("files".to_owned(), json!(digests.len()));
    digest_report.insert("store_ms".to_owned(), json!(millis(stored)));
    let digest_cases = [
        (
            "page_first",
            query(0, None, GlobalSearchDistinct::None, None),
        ),
        (
            "page_distinct_md5",
            query(0, None, GlobalSearchDistinct::Md5, None),
        ),
    ];
    for state in ["apart", "merged"] {
        if state == "merged" {
            let merging = Instant::now();
            global_search_store::fold_digests(case_dir, SCRATCH_EVIDENCE, search_id);
            digest_report.insert("merge_ms".to_owned(), json!(millis(merging)));
        }
        for (name, page_query) in &digest_cases {
            let (timing, page) = time(repeat, || {
                global_search_store::page(case_dir, SCRATCH_EVIDENCE, page_query)
            })?;
            digest_report.insert(
                format!("{name}_{state}"),
                json!({"timing": timing, "result": {"total": page.total, "items": page.items.len()}}),
            );
        }
    }
    Ok(json!({
        "store": "search",
        "rows": rows,
        "write_ms": write_ms,
        "finish_ms": finish_ms,
        "size": size,
        "reads": reads,
        "digests": digest_report,
    }))
}

// ----- file facts --------------------------------------------------------------------

fn bench_facts(
    case_dir: &Path,
    rows: Option<usize>,
    repeat: usize,
) -> anyhow::Result<serde_json::Value> {
    // Every file of the Win11 test volume hashed and identified.
    let rows = rows.unwrap_or(1_300_000);
    let node = |index: usize| format!("ntfs:part:2:{}", 64 + index * 3);
    let mut random = Lcg(11);
    let batch_rows = 5_000;

    let started = Instant::now();
    let mut index = 0;
    while index < rows {
        let end = (index + batch_rows).min(rows);
        let entries: HashMap<String, StoredDigest> = (index..end)
            .map(|at| {
                (
                    node(at),
                    StoredDigest {
                        md5: Some(hex(&mut random, 32)),
                        sha1: Some(hex(&mut random, 40)),
                        sha256: Some(hex(&mut random, 64)),
                        sm3: Some(hex(&mut random, 64)),
                    },
                )
            })
            .collect();
        facts_store::digests_merge(case_dir, SCRATCH_EVIDENCE, entries)?;
        index = end;
    }
    let digests_ms = millis(started);

    let labels = [
        "pdf",
        "zip",
        "pebin",
        "jpeg",
        "txt",
        "javascript",
        "sqlite",
        "png",
    ];
    let started = Instant::now();
    let mut index = 0;
    while index < rows {
        let end = (index + batch_rows).min(rows);
        let entries: HashMap<String, TypeIdentReport> = (index..end)
            .map(|at| {
                let label = labels[at % labels.len()];
                (
                    node(at),
                    TypeIdentReport {
                        label: label.to_owned(),
                        mime_type: format!("application/{label}"),
                        group: "document".to_owned(),
                        description: format!("{label} document"),
                        extensions: vec![label.to_owned()],
                        is_text: false,
                        score: 0.97,
                        inferred: true,
                        file_len: 4096 + random.below(1 << 20),
                    },
                )
            })
            .collect();
        facts_store::types_merge(case_dir, SCRATCH_EVIDENCE, entries)?;
        index = end;
    }
    let types_ms = millis(started);
    let files = database_files(&case_paths::evidence_db_path(
        case_dir,
        SCRATCH_EVIDENCE,
        EvidenceDb::Facts,
    ));
    let size = store_report(&files, rows as u64);

    // A page of the file list: 200 nodes spread over the volume.
    let page: Vec<String> = (0..200).map(|at| node(at * (rows / 200).max(1))).collect();
    let mut reads = serde_json::Map::new();
    let (timing, found) = time(repeat, || {
        facts_store::digests_load_nodes(case_dir, SCRATCH_EVIDENCE, &page)
    })?;
    reads.insert(
        "digests_page".to_owned(),
        json!({"timing": timing, "result": found.len()}),
    );
    let (timing, found) = time(repeat, || {
        facts_store::types_load_nodes(case_dir, SCRATCH_EVIDENCE, &page)
    })?;
    reads.insert(
        "types_page".to_owned(),
        json!({"timing": timing, "result": found.len()}),
    );
    let (timing, found) = time(1, || facts_store::digests_load(case_dir, SCRATCH_EVIDENCE))?;
    reads.insert(
        "digests_all".to_owned(),
        json!({"timing": timing, "result": found.len()}),
    );
    // One more merge of a small batch into the full store, as hashing a
    // selection does.
    let (timing, merged) = time(repeat, || {
        let entries: HashMap<String, StoredDigest> = (0..100)
            .map(|at| {
                (
                    node(at),
                    StoredDigest {
                        md5: Some(hex(&mut random, 32)),
                        ..StoredDigest::default()
                    },
                )
            })
            .collect();
        facts_store::digests_merge(case_dir, SCRATCH_EVIDENCE, entries)
    })?;
    reads.insert(
        "merge_100_into_full".to_owned(),
        json!({"timing": timing, "result": merged}),
    );
    Ok(json!({
        "store": "facts",
        "rows": rows,
        "write_ms": {"digests": digests_ms, "types": types_ms},
        "size": size,
        "reads": reads,
    }))
}

// ----- plugin records ------------------------------------------------------------------

fn bench_records(
    case_dir: &Path,
    rows: Option<usize>,
    repeat: usize,
) -> anyhow::Result<serde_json::Value> {
    // An event log parsed into records.
    let rows = rows.unwrap_or(1_000_000);
    let schema = RecordSchema::new("bench.event", "事件")
        .title("{user} {action}")
        .field(FieldSchema::new("time", "时间", FieldKind::Timestamp).timeline("event"))
        .field(FieldSchema::new("user", "用户", FieldKind::Text).key())
        .field(FieldSchema::new("action", "动作", FieldKind::Text))
        .field(FieldSchema::new("host", "主机", FieldKind::Ip))
        .field(FieldSchema::new("bytes", "字节", FieldKind::Size))
        .field(FieldSchema::new("message", "消息", FieldKind::Text));
    let run_id = "run_benchmark";
    record_store::begin_run(
        case_dir,
        SCRATCH_EVIDENCE,
        &NewRun {
            run_id,
            job_key: "bench/events#",
            plugin_id: "org.bench",
            plugin_version: "1",
            analyzer: "events",
            analyzer_name: "事件",
            category: "baseinfo",
            target: &RunTarget::default(),
            options: &json!({}),
            profile: &json!({}),
            inputs: &[],
            schema_hash: "fnv1a64:0",
            library_sha256: None,
            started_at: "2026-01-01T00:00:00Z",
        },
    )?;
    let mut random = Lcg(13);
    let started = Instant::now();
    let mut writer = RecordWriter::open(
        case_dir,
        SCRATCH_EVIDENCE,
        run_id,
        std::slice::from_ref(&schema),
    )?;
    let mut batch = Vec::with_capacity(1000);
    let base_epoch = 1_700_000_000i64;
    for index in 0..rows as i64 {
        let time = chrono::DateTime::from_timestamp(base_epoch + index * 37, 0)
            .context("timestamp")?
            .to_rfc3339();
        batch.push(WireRecord {
            record_type: "bench.event".to_owned(),
            values: vec![
                Value::from(time),
                Value::from(format!("user{}", random.below(500))),
                Value::from(WORDS[random.below(24) as usize]),
                Value::from(format!("10.0.{}.{}", random.below(256), random.below(256))),
                Value::from(random.below(1 << 20)),
                Value::from(sentence(&mut random, 90)),
            ],
            title: None,
            severity: None,
            sources: Vec::new(),
        });
        if batch.len() == 1000 {
            writer
                .insert_batch(&batch)
                .map_err(|error| anyhow::anyhow!("insert records: {error:?}"))?;
            batch.clear();
        }
    }
    writer
        .insert_batch(&batch)
        .map_err(|error| anyhow::anyhow!("insert records: {error:?}"))?;
    drop(writer);
    let insert_ms = millis(started);
    let started = Instant::now();
    record_store::publish(
        case_dir,
        SCRATCH_EVIDENCE,
        run_id,
        &RunCompletion {
            summary: None,
            finished_at: "2026-01-01T00:10:00Z",
            read_faults: &ReadFaultReport::default(),
            inputs: None,
            upstream: &[],
        },
    )?
    .context("run not published")?;
    let publish_ms = millis(started);
    let files = database_files(&case_paths::evidence_db_path(
        case_dir,
        SCRATCH_EVIDENCE,
        EvidenceDb::Records,
    ));
    let size = store_report(&files, rows as u64);

    let mut reads = serde_json::Map::new();
    let user_filter = [ColumnFilter {
        column: "user".to_owned(),
        values: vec!["user17".to_owned()],
    }];
    let pages: [(&str, Option<&str>, &[ColumnFilter], Option<&str>, bool, i64); 5] = [
        ("page_first", None, &[], None, false, 0),
        ("page_sorted_time_desc", None, &[], Some("time"), true, 0),
        ("page_keyword", Some("registry"), &[], None, false, 0),
        ("page_user_filter", None, &user_filter, None, false, 0),
        ("page_middle", None, &[], None, false, rows as i64 / 2),
    ];
    for (name, keyword, filters, sort, descending, skip) in pages {
        let (timing, total) = time(repeat, || {
            let connection = record_query::open(case_dir, SCRATCH_EVIDENCE)?.context("records")?;
            let page = record_query::records_page(
                &connection,
                &RecordsQuery {
                    run_id,
                    record_type: "bench.event",
                    keyword,
                    filters,
                    bcp_scope: None,
                    group: None,
                    sort,
                    descending,
                    skip,
                    limit: 100,
                },
            )?;
            Ok(page.total)
        })?;
        reads.insert(name.to_owned(), json!({"timing": timing, "result": total}));
    }
    let (timing, values) = time(repeat, || {
        let connection = record_query::open(case_dir, SCRATCH_EVIDENCE)?.context("records")?;
        let values = record_query::column_values(
            &connection,
            &ColumnValuesQuery {
                run_id,
                record_type: "bench.event",
                keyword: None,
                bcp_scope: None,
                group: None,
                column: "user",
                filters: &[],
                limit: 200,
            },
        )?;
        Ok(values.values.len())
    })?;
    reads.insert(
        "facet_user".to_owned(),
        json!({"timing": timing, "result": values}),
    );
    let (timing, points) = time(repeat, || {
        record_query::count_time_points(case_dir, SCRATCH_EVIDENCE)
    })?;
    reads.insert(
        "count_time_points".to_owned(),
        json!({"timing": timing, "result": points}),
    );
    Ok(json!({
        "store": "records",
        "rows": rows,
        "write_ms": {"insert": insert_ms, "publish": publish_ms},
        "size": size,
        "reads": reads,
    }))
}

// ----- process memory ------------------------------------------------------------------

/// The process's peak resident set size, where the platform reports it.
#[cfg(windows)]
fn peak_rss_bytes() -> Option<u64> {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            counters: *mut ProcessMemoryCounters,
            size: u32,
        ) -> i32;
    }

    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    // SAFETY: the pseudo handle of the current process is always valid, and
    // `counters` is a writable structure of the size passed with it.
    let filled =
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (filled != 0).then_some(counters.peak_working_set_size as u64)
}

/// The process's peak resident set size, where the platform reports it.
#[cfg(target_os = "linux")]
fn peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        let kib = line
            .strip_prefix("VmHWM:")?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?;
        kib.checked_mul(1024)
    })
}

/// The process's peak resident set size, where the platform reports it.
#[cfg(not(any(windows, target_os = "linux")))]
fn peak_rss_bytes() -> Option<u64> {
    None
}
