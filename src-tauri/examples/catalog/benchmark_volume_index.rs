//! Benchmark of the columnar volume index next to the SQLite one.
//!
//! Usage:
//!
//! ```text
//! just bench-volume-index --snapshot-path <tree.dirz> [--rounds N] [--skip-sqlite] [--out-dir DIR]
//! just bench-volume-index --image <image> [--volume <key>] [--rounds N] [--skip-sqlite] [--out-dir DIR]
//! ```
//!
//! Both index builds read the same `.dirz` snapshot: a case volume's
//! `tree-*.dirz`, or one this run writes from `--image` (the largest volume
//! unless `--volume` names one). With `--image` the walk is timed as well, in
//! two parts: the record scan alone (NTFS volumes) and the whole snapshot.
//! Rounds alternate the two builds. The report is one JSON object.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::catalog::filedb::filedb_store::{self, IndexSource};
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::{
    build_volume_snapshot, load_snapshot_header, snapshot_file_name, visit_snapshot_entries,
    DEFAULT_MAX_SNAPSHOT_ENTRIES,
};
use lovelycarve_lib::core::catalog::volume_index as bridge;
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::fs_all::FsAll;
use lovelycarve_lib::core::filesystem::tree::fs_tree::open_ntfs_volume_for_key;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use volume_index::{EntryKind, Parent, VolumeIndex};

fn main() -> anyhow::Result<()> {
    let config = Config::parse(std::env::args().skip(1))?;
    let scratch = match &config.out_dir {
        Some(_) => None,
        None => Some(tempfile::tempdir().context("create benchmark directory")?),
    };
    let out_dir = config
        .out_dir
        .as_deref()
        .or_else(|| scratch.as_ref().map(tempfile::TempDir::path))
        .context("no benchmark directory")?;
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("create benchmark directory {}", out_dir.display()))?;

    let (snapshot_path, walk) = match (&config.snapshot_path, &config.image) {
        (Some(path), _) => (path.clone(), None),
        (None, Some(image)) => {
            let (path, walk) = walk_image(image, config.volume.as_deref(), out_dir)?;
            (path, Some(walk))
        }
        (None, None) => anyhow::bail!("pass --snapshot-path or --image; use --help for usage"),
    };
    let header = load_snapshot_header(&snapshot_path)
        .with_context(|| format!("read snapshot header {}", snapshot_path.display()))?;
    let image_id = header.image_id.to_string();
    let volume_key = header.volume_key.to_string();
    let source = IndexSource {
        image_id: &image_id,
        volume_key: &volume_key,
        vol_id: 0,
        built_at: &header.built_at,
        fingerprint: "benchmark:unknown",
        truncated: false,
    };

    let started = Instant::now();
    let (_, rows) = visit_snapshot_entries(&snapshot_path, |_| Ok(()))?;
    let decode_ms = millis(started);

    let mut rounds = Vec::new();
    let columnar_path = out_dir.join("benchmark-index.lcx");
    for round in 0..config.rounds {
        remove_if_present(&columnar_path)?;
        let columnar = build_columnar(&snapshot_path, &columnar_path, &source)?;
        let sqlite = if config.skip_sqlite {
            None
        } else {
            let path = out_dir.join(format!("benchmark-index-{round}.db"));
            remove_if_present(&path)?;
            let started = Instant::now();
            filedb_store::build_index(&snapshot_path, &path, &source, None, None)?;
            let report = SqliteRound {
                total_ms: millis(started),
                bytes: std::fs::metadata(&path)?.len(),
            };
            remove_if_present(&path)?;
            Some(report)
        };
        rounds.push(Round { columnar, sqlite });
    }

    let queries = time_queries(&columnar_path)?;
    let report = Report {
        snapshot_path: snapshot_path.display().to_string(),
        snapshot_bytes: std::fs::metadata(&snapshot_path)?.len(),
        volume_key,
        rows,
        walk,
        decode_ms,
        rounds,
        queries,
        peak_rss_mib: peak_rss_bytes().map(mebibytes),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn mebibytes(bytes: u64) -> f64 {
    bytes as f64 / 1024.0 / 1024.0
}

fn remove_if_present(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

/// Walks one volume of `image_path` into a `.dirz` under `out_dir`.
fn walk_image(
    image_path: &Path,
    requested_volume: Option<&str>,
    out_dir: &Path,
) -> anyhow::Result<(PathBuf, WalkReport)> {
    let image = Arc::new(
        EvidenceSession::open(image_path)
            .with_context(|| format!("open image {}", image_path.display()))?,
    );
    let volumes = FsAll::for_image(&image);
    let volume_key = match requested_volume {
        Some(key) => key.to_string(),
        None => volumes
            .entries()
            .iter()
            .max_by_key(|entry| entry.size)
            .map(|entry| entry.volume_key.to_string())
            .context("the image has no volume")?,
    };
    let cancel = CancellationToken::new();

    // The record scan alone, twice: the second pass reads from the page cache.
    let mut scan_ms = Vec::new();
    if let Some(opened) = open_ntfs_volume_for_key(&image, &volume_key) {
        let volume = opened.context("open NTFS volume")?;
        for _ in 0..2 {
            let started = Instant::now();
            let (edges, streams, _) =
                volume.scan_tree_edges(DEFAULT_MAX_SNAPSHOT_ENTRIES, &cancel, &mut |_| {})?;
            scan_ms.push(millis(started));
            drop((edges, streams));
        }
    }

    let snapshot_path = out_dir.join(snapshot_file_name(&image.id, &volume_key));
    remove_if_present(&snapshot_path)?;
    let started = Instant::now();
    let built = build_volume_snapshot(
        &image,
        &volume_key,
        &snapshot_path,
        DEFAULT_MAX_SNAPSHOT_ENTRIES,
        "2026-12-01T00:00:00.000Z".to_string(),
        &cancel,
        &mut |_| {},
    )?;
    let report = WalkReport {
        image: image_path.display().to_string(),
        scan_ms,
        snapshot_ms: millis(started),
        entries: built.entry_count,
        truncated: built.truncated,
    };
    Ok((snapshot_path, report))
}

/// One columnar build, timed by stage, then opened and verified.
fn build_columnar(
    snapshot_path: &Path,
    output: &Path,
    source: &IndexSource<'_>,
) -> anyhow::Result<ColumnarRound> {
    let total = Instant::now();
    let started = Instant::now();
    let builder = bridge::collect_snapshot(snapshot_path, source, None, None)?;
    let collect_ms = millis(started);
    let started = Instant::now();
    let built = bridge::finish_index(builder, source.truncated, None)?;
    let finish_ms = millis(started);
    let timings = |timed: &[(&'static str, std::time::Duration)]| -> Vec<Phase> {
        timed
            .iter()
            .map(|&(label, elapsed)| Phase {
                label,
                ms: elapsed.as_secs_f64() * 1000.0,
            })
            .collect()
    };
    let phases = timings(&built.stats().phases);
    let tasks = timings(&built.stats().tasks);
    let started = Instant::now();
    let bytes = bridge::write_index(&built, output)?;
    let write_ms = millis(started);
    let total_ms = millis(total);
    // Taken while the builder's output is still held: with `--snapshot-path`
    // and `--skip-sqlite` the first round's value is the build's own peak.
    let peak_rss_mib = peak_rss_bytes().map(mebibytes);
    drop(built);

    let started = Instant::now();
    let index = VolumeIndex::open(output)?;
    let open_ms = millis(started);
    let started = Instant::now();
    index.verify()?;
    Ok(ColumnarRound {
        collect_ms,
        finish_ms,
        phases,
        tasks,
        write_ms,
        total_ms,
        peak_rss_mib,
        bytes,
        bytes_per_row: bytes as f64 / index.row_count().max(1) as f64,
        open_ms,
        verify_ms: millis(started),
    })
}

/// Times a few reads against the file, each on a freshly opened index, so the
/// cost of mapping and first touching the pages is part of the number.
fn time_queries(path: &Path) -> anyhow::Result<QueryReport> {
    let fresh = || VolumeIndex::open(path).context("open benchmark index");

    let index = fresh()?;
    let started = Instant::now();
    let root_children = index.children(None).count();
    let root_listing_ms = millis(started);

    let index = fresh()?;
    let started = Instant::now();
    let mut biggest = (0u32, 0u32);
    let mut directories = 0u64;
    for row in 0..index.row_count() {
        if let Some(stats) = index.dir_stats(row) {
            directories += 1;
            if stats.children > biggest.1 {
                biggest = (row, stats.children);
            }
        }
    }
    let directory_stats_ms = millis(started);

    let index = fresh()?;
    let started = Instant::now();
    let children: Vec<u32> = index.children(Some(biggest.0)).collect();
    let biggest_listing_ms = millis(started);
    let started = Instant::now();
    let mut name_bytes = 0usize;
    for &row in children.iter().take(500) {
        let node = bridge::node_of(index.entry(row)?);
        name_bytes += node.name.len();
    }
    let first_page_nodes_ms = millis(started);
    anyhow::ensure!(children.len() as u32 == biggest.1, "child count mismatch");

    // Every 13th row's id, looked up again.
    let index = fresh()?;
    let ids: Vec<String> = (0..index.row_count())
        .step_by(13)
        .map(|row| index.nid(row).map(str::to_string))
        .collect::<Result<_, _>>()?;
    let index = fresh()?;
    let started = Instant::now();
    let mut found = 0usize;
    for id in &ids {
        found += usize::from(index.row_by_nid(id)?.is_some());
    }
    let id_lookups_ms = millis(started);
    anyhow::ensure!(found == ids.len(), "an indexed id was not found");

    // Every 13th row again, by its parent and lowercase name.
    let index = fresh()?;
    let mut named: Vec<(Option<u32>, String)> = Vec::new();
    for row in (0..index.row_count()).step_by(13) {
        let parent = match index.parent(row)? {
            Parent::Root => None,
            Parent::Row(above) => Some(above),
            Parent::Orphan => continue,
        };
        named.push((parent, index.name(row)?.to_lowercase()));
    }
    let index = fresh()?;
    let started = Instant::now();
    let mut matches = 0usize;
    for (parent, name_low) in &named {
        matches += index.children_by_name(*parent, name_low)?.len();
    }
    let name_lookups_ms = millis(started);
    anyhow::ensure!(matches >= named.len(), "a listed name was not found");

    let index = fresh()?;
    let started = Instant::now();
    let mut path_bytes = 0u64;
    for row in 0..index.row_count() {
        path_bytes += index.path(row)?.len() as u64;
    }
    let all_paths_ms = millis(started);

    let index = fresh()?;
    let started = Instant::now();
    let mut files = 0u64;
    for row in 0..index.row_count() {
        let entry = index.entry(row)?;
        files += u64::from(entry.kind == EntryKind::File);
    }
    let all_entries_ms = millis(started);

    Ok(QueryReport {
        root_children,
        root_listing_ms,
        directories,
        directory_stats_ms,
        biggest_directory_children: biggest.1,
        biggest_listing_ms,
        first_page_nodes_ms,
        first_page_name_bytes: name_bytes,
        id_lookups: ids.len(),
        id_lookups_ms,
        name_lookups: named.len(),
        name_lookups_ms,
        average_path_bytes: path_bytes as f64 / index.row_count().max(1) as f64,
        all_paths_ms,
        files,
        all_entries_ms,
    })
}

#[derive(Debug)]
struct Config {
    snapshot_path: Option<PathBuf>,
    image: Option<PathBuf>,
    volume: Option<String>,
    out_dir: Option<PathBuf>,
    rounds: usize,
    skip_sqlite: bool,
}

impl Config {
    fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Self> {
        let mut config = Self {
            snapshot_path: None,
            image: None,
            volume: None,
            out_dir: None,
            rounds: 3,
            skip_sqlite: false,
        };
        let mut args = args.into_iter();
        let value = |args: &mut dyn Iterator<Item = String>, name: &str| {
            args.next()
                .with_context(|| format!("{name} requires a value"))
        };
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--snapshot-path" => {
                    config.snapshot_path = Some(PathBuf::from(value(&mut args, &arg)?));
                }
                "--image" => config.image = Some(PathBuf::from(value(&mut args, &arg)?)),
                "--volume" => config.volume = Some(value(&mut args, &arg)?),
                "--out-dir" => config.out_dir = Some(PathBuf::from(value(&mut args, &arg)?)),
                "--rounds" => {
                    config.rounds = value(&mut args, &arg)?
                        .parse()
                        .context("--rounds takes a number")?;
                }
                "--skip-sqlite" => config.skip_sqlite = true,
                "--help" | "-h" => {
                    println!(
                        "usage: benchmark_volume_index (--snapshot-path PATH | --image PATH \
                         [--volume KEY]) [--rounds N] [--skip-sqlite] [--out-dir DIR]"
                    );
                    std::process::exit(0);
                }
                other => anyhow::bail!("unknown argument {other}; use --help for usage"),
            }
        }
        anyhow::ensure!(config.rounds > 0, "--rounds must be greater than zero");
        Ok(config)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    snapshot_path: String,
    snapshot_bytes: u64,
    volume_key: String,
    rows: usize,
    walk: Option<WalkReport>,
    /// Reading the `.dirz` alone; both builds pay it.
    decode_ms: f64,
    rounds: Vec<Round>,
    queries: QueryReport,
    peak_rss_mib: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WalkReport {
    image: String,
    /// The NTFS record scan alone, first and second pass.
    scan_ms: Vec<f64>,
    /// The whole snapshot: scan, tree assembly, `.dirz` encoding.
    snapshot_ms: f64,
    entries: u64,
    truncated: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Round {
    columnar: ColumnarRound,
    sqlite: Option<SqliteRound>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ColumnarRound {
    /// Reading the `.dirz` and handing its entries to the builder.
    collect_ms: f64,
    finish_ms: f64,
    phases: Vec<Phase>,
    /// The parts of the phases, each timed on its own. Parts of one phase may
    /// run side by side, so they need not add up to it.
    tasks: Vec<Phase>,
    write_ms: f64,
    total_ms: f64,
    /// The process's peak resident set size once this build was written.
    peak_rss_mib: Option<f64>,
    bytes: u64,
    bytes_per_row: f64,
    open_ms: f64,
    verify_ms: f64,
}

#[derive(Debug, Serialize)]
struct Phase {
    label: &'static str,
    ms: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SqliteRound {
    total_ms: f64,
    bytes: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct QueryReport {
    root_children: usize,
    root_listing_ms: f64,
    directories: u64,
    directory_stats_ms: f64,
    biggest_directory_children: u32,
    biggest_listing_ms: f64,
    first_page_nodes_ms: f64,
    first_page_name_bytes: usize,
    id_lookups: usize,
    id_lookups_ms: f64,
    name_lookups: usize,
    name_lookups_ms: f64,
    average_path_bytes: f64,
    all_paths_ms: f64,
    files: u64,
    all_entries_ms: f64,
}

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
