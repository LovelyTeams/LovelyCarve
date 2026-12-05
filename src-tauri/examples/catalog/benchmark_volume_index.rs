//! Benchmark of building and reading a volume index.
//!
//! Usage:
//!
//! ```text
//! just run-example-fast benchmark_volume_index --image <image> [--volume <key>] [--rounds N] [--out-dir DIR]
//! just run-example-fast benchmark_volume_index --entries <count> [--rounds N] [--out-dir DIR]
//! ```
//!
//! With `--image`, every round walks one volume of the image (the largest
//! unless `--volume` names one) straight into an index, as the application
//! does: the first round reads the volume's metadata cold, later ones from the
//! page cache. On an NTFS volume the record scan alone is timed as well. With
//! `--entries`, the rows are generated instead: a tree of directories, eight
//! to a level, holding the files between them.
//!
//! A round is timed by stage (rows, layout, write, open, full check), and the
//! file of the last round then answers a few reads. The report is one JSON
//! object.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::{
    SnapshotEntry, DEFAULT_MAX_SNAPSHOT_ENTRIES,
};
use lovelycarve_lib::core::catalog::volume_index::{self as bridge, IndexSource};
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::fs_all::FsAll;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{
    open_ntfs_volume_for_key, FsNode, Mactb, NodeKind,
};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use volume_index::{BuiltIndex, EntryKind, IndexBuilder, Parent, VolumeIndex};

const BUILT_AT: &str = "2026-12-01T00:00:00.000Z";
const SYNTHETIC_VOLUME: &str = "part:0";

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
    let output = out_dir.join("benchmark-index.lcx");

    let mut report = match &config.rows {
        Rows::Image { path, volume } => {
            bench_image(path, volume.as_deref(), &output, config.rounds)?
        }
        Rows::Synthetic { entries } => bench_synthetic(*entries, &output, config.rounds)?,
    };
    report.queries = Some(time_queries(&output)?);
    report.peak_rss_mib = peak_rss_bytes().map(mebibytes);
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

/// The rows of one round, laid out as an index.
struct LaidOut {
    built: BuiltIndex,
    /// Getting the rows into the builder: the walk, or the generator.
    rows_ms: f64,
    /// Sorting the rows and laying out the columns.
    layout_ms: f64,
    truncated: bool,
}

/// Rounds of walking one volume of `image_path` into an index.
fn bench_image(
    image_path: &Path,
    requested_volume: Option<&str>,
    output: &Path,
    rounds: usize,
) -> anyhow::Result<Report> {
    let image = Arc::new(
        EvidenceSession::open(image_path)
            .with_context(|| format!("open image {}", image_path.display()))?,
    );
    let volumes = FsAll::for_image(&image);
    let entry = match requested_volume {
        Some(key) => volumes
            .entries()
            .iter()
            .find(|entry| &*entry.volume_key == key)
            .with_context(|| format!("the image has no volume {key}"))?,
        None => volumes
            .entries()
            .iter()
            .max_by_key(|entry| entry.size)
            .context("the image has no volume")?,
    };
    let volume_key = entry.volume_key.to_string();
    let fingerprint = image.evidence_fingerprint();
    let source = IndexSource {
        image_id: &image.id,
        volume_key: &volume_key,
        vol_id: entry.vol_id,
        built_at: BUILT_AT,
        fingerprint: &fingerprint,
        truncated: false,
    };
    let cancel = CancellationToken::new();

    let mut timed = Vec::new();
    let mut truncated = false;
    for _ in 0..rounds {
        let mut lay_out = || -> anyhow::Result<LaidOut> {
            let started = Instant::now();
            let mut walked_at = None;
            let walked = bridge::walk_volume_index(
                &image,
                &source,
                DEFAULT_MAX_SNAPSHOT_ENTRIES,
                &cancel,
                &mut |_| {},
                &mut |_| walked_at = Some(Instant::now()),
            )?;
            let laid_out_at = Instant::now();
            let walked_at = walked_at.context("the walk did not report its end")?;
            Ok(LaidOut {
                built: walked.built,
                rows_ms: (walked_at - started).as_secs_f64() * 1000.0,
                layout_ms: (laid_out_at - walked_at).as_secs_f64() * 1000.0,
                truncated: walked.truncated,
            })
        };
        let (round, cut_short) = time_round(&mut lay_out, output)?;
        truncated = cut_short;
        timed.push(round);
    }

    // The record scan alone, twice. It runs after the rounds, so both passes
    // read from the page cache.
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

    Ok(Report {
        source: image_path.display().to_string(),
        volume_key,
        truncated,
        scan_ms,
        rounds: timed,
        queries: None,
        peak_rss_mib: None,
    })
}

/// Rounds of laying out `entries` generated rows as an index.
fn bench_synthetic(entries: usize, output: &Path, rounds: usize) -> anyhow::Result<Report> {
    let source = IndexSource {
        image_id: "benchmark-image",
        volume_key: SYNTHETIC_VOLUME,
        vol_id: 0,
        built_at: BUILT_AT,
        fingerprint: "benchmark:synthetic",
        truncated: false,
    };
    let mut timed = Vec::new();
    for _ in 0..rounds {
        let mut lay_out = || -> anyhow::Result<LaidOut> {
            let started = Instant::now();
            let mut builder = IndexBuilder::new(bridge::identity_of(&source, 0));
            let mut pushed = 0usize;
            synthetic_rows(entries, &mut |entry| {
                pushed += 1;
                bridge::push_entry(&mut builder, entry)
            })?;
            anyhow::ensure!(pushed == entries, "generated {pushed} of {entries} rows");
            let rows_ms = millis(started);
            let started = Instant::now();
            let built = bridge::finish_index(builder, false, None)?;
            Ok(LaidOut {
                built,
                rows_ms,
                layout_ms: millis(started),
                truncated: false,
            })
        };
        timed.push(time_round(&mut lay_out, output)?.0);
    }
    Ok(Report {
        source: "synthetic".to_string(),
        volume_key: SYNTHETIC_VOLUME.to_string(),
        truncated: false,
        scan_ms: Vec::new(),
        rounds: timed,
        queries: None,
        peak_rss_mib: None,
    })
}

/// Hands `count` rows of a generated volume to `push`: one directory for
/// every 64 rows, eight directories to a level, the files spread over them,
/// with the ids, sizes and timestamps of an NTFS walk. Directories come
/// before the rows listed in them.
fn synthetic_rows(
    count: usize,
    push: &mut dyn FnMut(&SnapshotEntry) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    const EXTENSIONS: &[&str] = &["txt", "log", "jpg", "pdf", "dll", "dat", "json", ""];
    let stamp = |seed: u64| {
        format!(
            "20{:02}-{:02}-{:02}T{:02}:{:02}:{:02}.{:07}00+00:00",
            15 + seed % 11,
            1 + seed % 12,
            1 + seed % 28,
            seed % 24,
            seed % 60,
            (seed / 7) % 60,
            (seed * 7919) % 10_000_000,
        )
    };
    let row = |record: u64, parent: &str, name: String, kind: NodeKind, path: String| {
        let id = format!("ntfs:{SYNTHETIC_VOLUME}:{record}");
        SnapshotEntry {
            parent: parent.to_string(),
            path,
            node: FsNode {
                id,
                name,
                parent_id: Some(parent.to_string()),
                kind,
                size: if kind == NodeKind::Dir {
                    0
                } else {
                    (record * 4099) % 5_000_000
                },
                deleted: kind == NodeKind::File && record % 97 == 0,
                inode: Some(record),
                timestamps: Mactb {
                    modified: Some(stamp(record)),
                    accessed: Some(stamp(record + 1)),
                    created: Some(stamp(record + 2)),
                    mft_changed: Some(stamp(record + 3)),
                    birth: None,
                },
                link_target: None,
                has_snapshot: false,
            },
        }
    };

    let directory_count = count / 64;
    // `(node id, path)` of every directory; the volume itself comes first.
    let mut directories = vec![(SYNTHETIC_VOLUME.to_string(), String::new())];
    for number in 1..=directory_count {
        let (parent, parent_path) = &directories[(number - 1) / 8];
        let name = format!("dir-{number}");
        let entry = row(
            number as u64,
            parent,
            name.clone(),
            NodeKind::Dir,
            format!("{parent_path}/{name}"),
        );
        push(&entry)?;
        directories.push((entry.node.id, entry.path));
    }
    for number in 0..count - directory_count {
        let (parent, parent_path) = &directories[number % directories.len()];
        let extension = EXTENSIONS[number % EXTENSIONS.len()];
        let name = if extension.is_empty() {
            format!("file-{number}")
        } else {
            format!("file-{number}.{extension}")
        };
        let path = format!("{parent_path}/{name}");
        push(&row(
            (directory_count + 1 + number) as u64,
            parent,
            name,
            NodeKind::File,
            path,
        ))?;
    }
    Ok(())
}

/// One round: the rows laid out by `lay_out`, written to the new file
/// `output`, opened again and checked in full. Returns the timings and
/// whether the rows were cut short.
fn time_round(
    lay_out: &mut dyn FnMut() -> anyhow::Result<LaidOut>,
    output: &Path,
) -> anyhow::Result<(Round, bool)> {
    remove_if_present(output)?;
    let total = Instant::now();
    let laid_out = lay_out()?;
    let timings = |timed: &[(&'static str, std::time::Duration)]| -> Vec<Phase> {
        timed
            .iter()
            .map(|&(label, elapsed)| Phase {
                label,
                ms: elapsed.as_secs_f64() * 1000.0,
            })
            .collect()
    };
    let phases = timings(&laid_out.built.stats().phases);
    let tasks = timings(&laid_out.built.stats().tasks);
    let started = Instant::now();
    let bytes = bridge::write_index(&laid_out.built, output)?;
    let write_ms = millis(started);
    let total_ms = millis(total);
    // Taken while the laid-out index is still held: the first round's value
    // is the peak of one build.
    let peak_rss_mib = peak_rss_bytes().map(mebibytes);
    let LaidOut {
        built,
        rows_ms,
        layout_ms,
        truncated,
    } = laid_out;
    drop(built);

    let started = Instant::now();
    let index = VolumeIndex::open(output)?;
    let open_ms = millis(started);
    let started = Instant::now();
    index.verify()?;
    let round = Round {
        rows: index.row_count(),
        rows_ms,
        layout_ms,
        phases,
        tasks,
        write_ms,
        total_ms,
        peak_rss_mib,
        bytes,
        bytes_per_row: bytes as f64 / f64::from(index.row_count().max(1)),
        open_ms,
        verify_ms: millis(started),
    };
    Ok((round, truncated))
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
        average_path_bytes: path_bytes as f64 / f64::from(index.row_count().max(1)),
        all_paths_ms,
        files,
        all_entries_ms,
    })
}

/// Where the rows of a round come from.
#[derive(Debug)]
enum Rows {
    Image {
        path: PathBuf,
        volume: Option<String>,
    },
    Synthetic {
        entries: usize,
    },
}

#[derive(Debug)]
struct Config {
    rows: Rows,
    out_dir: Option<PathBuf>,
    rounds: usize,
}

impl Config {
    fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Self> {
        const USAGE: &str = "usage: benchmark_volume_index (--image PATH [--volume KEY] | \
                             --entries COUNT) [--rounds N] [--out-dir DIR]";
        let mut image = None;
        let mut volume = None;
        let mut entries = None;
        let mut out_dir = None;
        let mut rounds = 3usize;
        let mut args = args.into_iter();
        let value = |args: &mut dyn Iterator<Item = String>, name: &str| {
            args.next()
                .with_context(|| format!("{name} requires a value"))
        };
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--image" => image = Some(PathBuf::from(value(&mut args, &arg)?)),
                "--volume" => volume = Some(value(&mut args, &arg)?),
                "--entries" => {
                    entries = Some(
                        value(&mut args, &arg)?
                            .parse::<usize>()
                            .context("--entries takes a number")?,
                    );
                }
                "--out-dir" => out_dir = Some(PathBuf::from(value(&mut args, &arg)?)),
                "--rounds" => {
                    rounds = value(&mut args, &arg)?
                        .parse()
                        .context("--rounds takes a number")?;
                }
                "--help" | "-h" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                other => anyhow::bail!("unknown argument {other}; {USAGE}"),
            }
        }
        anyhow::ensure!(rounds > 0, "--rounds must be greater than zero");
        let rows = match (image, entries) {
            (Some(path), None) => Rows::Image { path, volume },
            (None, Some(entries)) => {
                anyhow::ensure!(volume.is_none(), "--volume needs --image");
                anyhow::ensure!(
                    u32::try_from(entries).is_ok(),
                    "--entries is at most {}",
                    u32::MAX
                );
                Rows::Synthetic { entries }
            }
            (Some(_), Some(_)) => anyhow::bail!("pass --image or --entries, not both"),
            (None, None) => anyhow::bail!("{USAGE}"),
        };
        Ok(Self {
            rows,
            out_dir,
            rounds,
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    /// The image walked, or `synthetic`.
    source: String,
    volume_key: String,
    /// The last walk stopped at its entry cap.
    truncated: bool,
    /// The NTFS record scan alone, two passes from the page cache.
    scan_ms: Vec<f64>,
    rounds: Vec<Round>,
    queries: Option<QueryReport>,
    peak_rss_mib: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Round {
    rows: u32,
    /// Getting the rows into the builder: the walk, or the generator.
    rows_ms: f64,
    /// Sorting the rows and laying out the columns.
    layout_ms: f64,
    phases: Vec<Phase>,
    /// The parts of the phases, each timed on its own. Parts of one phase may
    /// run side by side, so they need not add up to it.
    tasks: Vec<Phase>,
    write_ms: f64,
    /// Rows, layout and write.
    total_ms: f64,
    /// The process's peak resident set size once this index was written.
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
