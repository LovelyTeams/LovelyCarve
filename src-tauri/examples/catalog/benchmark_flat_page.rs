//! Real-image timings of the flat file listing (`fs_flat_page`) on a volume
//! index.
//!
//! Opens an image, walks one volume (the largest unless one is named) into
//! its index, then times the paged flat queries against the index file: the
//! first page, deep offsets, keyword and glob filters, sorts, a subtree and
//! the extension histogram. Each query runs twice: on a freshly opened index
//! (cold: the pages of the file are mapped but not yet touched by this
//! reader) and again on the same reader (warm). For comparison it also times
//! the path without an index once: a live walk, then filter, sort and page
//! in memory.
//!
//! Usage:
//!
//! ```text
//! just run-example-fast benchmark_flat_page <image> [volume_key]
//! ```

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::catalog::flat_query::{
    flat_filter_keeps, FlatFileFilter, FlatSort, FlatSortKey, FsFlatPage,
};
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::DEFAULT_MAX_SNAPSHOT_ENTRIES;
use lovelycarve_lib::core::catalog::volume_index::{
    self, FlatIndexPage, FlatPageQuery, IndexSource, VolumeIndex,
};
use lovelycarve_lib::core::filesystem::evidence_session::EvidenceSession;
use lovelycarve_lib::core::filesystem::fs_all::FsAll;
use lovelycarve_lib::core::filesystem::tree::fs_tree::{self, FsNode, FsWalkEntry, NodeKind};
use tokio_util::sync::CancellationToken;

const PAGE: usize = 100;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .context("usage: benchmark_flat_page <image> [volume_key]")?;
    let requested_volume = args.next();

    let image = Arc::new(EvidenceSession::open(&path)?);
    println!(
        "image: {path} ({:?}, {:.1} GiB) id={}",
        image.info().source_format,
        image.len() as f64 / 1024.0 / 1024.0 / 1024.0,
        image.id
    );

    let fs_all = FsAll::for_image(&image);
    let volume = requested_volume
        .map(|key| {
            fs_all
                .entries()
                .iter()
                .find(|entry| entry.volume_key == key)
                .cloned()
                .with_context(|| format!("volume {key} not in fs_all"))
        })
        .transpose()?
        .or_else(|| {
            fs_all
                .entries()
                .iter()
                .max_by_key(|entry| entry.size)
                .cloned()
        })
        .context("fs_all has no volume")?;
    let volume_key = volume.volume_key.clone();
    let vol_id = fs_all
        .vol_id_of(&volume_key)
        .with_context(|| format!("volume {volume_key} not in fs_all"))?;
    println!(
        "volume: key={volume_key} vol_id={vol_id} size={:.1} GiB",
        volume.size as f64 / 1024.0 / 1024.0 / 1024.0
    );

    // The index, built as the application's background task builds it.
    let work_dir = tempfile::tempdir()?;
    let index_path = work_dir.path().join("index.lcx");
    let cancel = CancellationToken::new();
    let mut last = 0u64;
    let mut on_walked = |count: u64| {
        if count >= last + 200_000 {
            last = count;
            println!("  .. walked {count} entries");
        }
    };
    let started = Instant::now();
    let mut walked_at = None;
    let walked = volume_index::walk_volume_index(
        &image,
        &IndexSource {
            image_id: &image.id,
            volume_key: &volume_key,
            vol_id,
            built_at: "2026-12-01T00:00:00Z",
            fingerprint: &image.evidence_fingerprint(),
            truncated: false,
        },
        DEFAULT_MAX_SNAPSHOT_ENTRIES,
        &cancel,
        &mut on_walked,
        &mut |_| walked_at = Some(Instant::now()),
    )?;
    let laid_out_at = Instant::now();
    let walked_at = walked_at.context("the walk did not report its end")?;
    let walk_secs = (walked_at - started).as_secs_f64();
    let layout_secs = (laid_out_at - walked_at).as_secs_f64();
    println!(
        "index build: walked {} entries truncated={} in {walk_secs:.1}s, laid out in \
         {layout_secs:.1}s",
        walked.entry_count, walked.truncated
    );
    let started = Instant::now();
    volume_index::write_verified(&walked.built, &index_path)?;
    let write_secs = started.elapsed().as_secs_f64();
    let index_bytes = std::fs::metadata(&index_path)?.len();
    println!(
        "index file: written and checked in {write_secs:.1}s ({:.1} MiB)",
        index_bytes as f64 / 1024.0 / 1024.0
    );
    let rows = walked.entry_count;
    drop(walked);

    // The queries. Each is reported cold and warm, with its hit count.
    println!("\nfs_flat_page against the volume index (page size {PAGE}):");
    println!(
        "{:<44} {:>10} {:>10} {:>9} {:>12}",
        "query", "cold ms", "warm ms", "items", "total"
    );

    let empty = FlatFileFilter::default();
    let default_sort = FlatSort::default();

    let index = volume_index::open(&index_path)?;
    let first = run_query(
        &index,
        &volume_key,
        &volume_key,
        &empty,
        default_sort,
        0,
        PAGE,
        0,
    )?;
    let total = first.total as usize;

    // As in the application: the first page names the deleted directories
    // whose rows are spliced in from a live walk. The command layer splices
    // them once and caches the rows per start, and later deep pages narrow
    // the window from below by the number of spliced rows. The benchmark
    // splices once as well before it times the deep pages.
    let spliced_total = if first.deleted_dirs.is_empty() {
        0
    } else {
        let started = Instant::now();
        let mut walker = fs_tree::FsSession::new(&image);
        let no_prune = |_node: &FsNode| -> bool { false };
        let mut spliced = 0usize;
        for (dir_id, _dir_path) in &first.deleted_dirs {
            // What is left of a deleted directory often cannot be listed.
            let _unlisted_remains = walker.walk_visit_from_pruned(
                dir_id,
                &mut |entry| {
                    if matches!(entry.node.kind, NodeKind::File | NodeKind::Symlink) {
                        spliced += 1;
                    }
                    Ok(true)
                },
                &no_prune,
            )?;
        }
        println!(
            "splice walk: {spliced} rows from {} deleted dirs in {:.1}s (cached per start in the \
             application)",
            first.deleted_dirs.len(),
            started.elapsed().as_secs_f64()
        );
        spliced
    };

    let deep_skip = total.saturating_sub(PAGE + 1) / 2;
    let last_skip = total.saturating_sub(PAGE);
    let deep_floor = deep_skip.saturating_sub(spliced_total);
    let last_floor = last_skip.saturating_sub(spliced_total);

    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "default sort (Type,Name), page 0",
        &empty,
        default_sort,
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        &format!("default sort, offset {deep_skip} (middle, floored window)"),
        &empty,
        default_sort,
        deep_skip,
        deep_floor,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        &format!("default sort, offset {last_skip} (tail, floored window)"),
        &empty,
        default_sort,
        last_skip,
        last_floor,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "sort name asc (natural order), page 0",
        &empty,
        FlatSort {
            key: Some(FlatSortKey::Name),
            desc: false,
        },
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "sort size desc, page 0",
        &empty,
        FlatSort {
            key: Some(FlatSortKey::Size),
            desc: true,
        },
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "sort modified desc, page 0",
        &empty,
        FlatSort {
            key: Some(FlatSortKey::Modified),
            desc: true,
        },
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "keyword 'e' (broad), page 0",
        &FlatFileFilter {
            keyword: Some("e".into()),
            ..FlatFileFilter::default()
        }
        .normalized(),
        default_sort,
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "keyword 'passwd' (sparse), page 0",
        &FlatFileFilter {
            keyword: Some("passwd".into()),
            ..FlatFileFilter::default()
        }
        .normalized(),
        default_sort,
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "name glob '*.conf', page 0",
        &FlatFileFilter {
            name_query: Some("*.conf".into()),
            ..FlatFileFilter::default()
        }
        .normalized(),
        default_sort,
        0,
        0,
    )?;
    run_and_report(
        &index_path,
        &volume_key,
        &volume_key,
        "size>=1MiB + sort size desc, page 0",
        &FlatFileFilter {
            size_ge: Some(1024 * 1024),
            ..FlatFileFilter::default()
        },
        FlatSort {
            key: Some(FlatSortKey::Size),
            desc: true,
        },
        0,
        0,
    )?;

    // A subtree: the first directory under the volume that holds directories
    // of its own and at least a thousand files (such as `/usr`).
    if let Some(start) = find_deep_directory(&index, &volume_key)? {
        let label = format!("subtree {} (page 0)", start.1);
        run_and_report(
            &index_path,
            &volume_key,
            &start.0,
            &label,
            &empty,
            default_sort,
            0,
            0,
        )?;
        let deep_in_subtree = start.2.saturating_sub(PAGE + 1) / 2;
        run_and_report(
            &index_path,
            &volume_key,
            &start.0,
            &format!("subtree {}, offset {deep_in_subtree}", start.1),
            &empty,
            default_sort,
            deep_in_subtree.max(1),
            0,
        )?;
    } else {
        println!(
            "{:<44} (no directory with directories of its own found for a subtree)",
            "-"
        );
    }

    // The extension histogram behind the category bar.
    let fresh = volume_index::open(&index_path)?;
    let started = Instant::now();
    let histogram = volume_index::flat_ext_counts(&fresh, &volume_key, &volume_key)?
        .context("ext counts should be covered")?;
    let histogram_cold_ms = ms(started);
    let started = Instant::now();
    let warm_histogram = volume_index::flat_ext_counts(&fresh, &volume_key, &volume_key)?
        .context("ext counts should be covered")?;
    anyhow::ensure!(
        warm_histogram.total == histogram.total,
        "warm histogram total drifted"
    );
    println!(
        "{:<44} {:>10.1} {:>10.1} {:>9} {:>12}",
        "fs_flat_ext_counts (histogram)",
        histogram_cold_ms,
        ms(started),
        histogram.counts.len(),
        histogram.total
    );
    println!(
        "deleted dirs under volume (spliced from a live walk): {}",
        first.deleted_dirs.len()
    );

    // Without an index: a live walk, then filter, sort and page in memory.
    println!("\nwithout an index (live walk, then filter, sort and page in memory):");
    let started = Instant::now();
    let mut walker = fs_tree::FsSession::new(&image);
    let no_prune = |_node: &FsNode| -> bool { false };
    let mut live_rows: Vec<FsWalkEntry> = Vec::new();
    let unreadable = walker.walk_visit_from_pruned(
        &volume_key,
        &mut |entry| {
            if matches!(entry.node.kind, NodeKind::File | NodeKind::Symlink) {
                live_rows.push(entry.clone());
            }
            Ok(true)
        },
        &no_prune,
    )?;
    let live_walk_secs = started.elapsed().as_secs_f64();
    let started = Instant::now();
    let fallback = page_from_rows(&live_rows, &empty, default_sort, 0, PAGE);
    let page_ms = ms(started);
    println!(
        "  live walk: {} file rows in {live_walk_secs:.1}s ({} unreadable directories); \
         filter+sort+page(100): {page_ms:.1} ms (the first call pays the walk, then cached per \
         start)",
        live_rows.len(),
        unreadable.count
    );
    println!(
        "  page 0 total = {} (the index said {total})",
        fallback.total
    );

    let report = serde_json::json!({
        "image": path,
        "imageId": image.id,
        "volumeKey": volume_key,
        "indexRows": rows,
        "walkSeconds": walk_secs,
        "layoutSeconds": layout_secs,
        "writeSeconds": write_secs,
        "indexBytes": index_bytes,
        "flatTotal": total,
        "liveRows": live_rows.len(),
    });
    println!("\nsummary json:\n{report}");
    Ok(())
}

fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

#[allow(clippy::too_many_arguments)]
fn run_query(
    index: &VolumeIndex,
    volume_key: &str,
    parent_id: &str,
    filter: &FlatFileFilter,
    sort: FlatSort,
    skip: usize,
    limit: usize,
    window_floor: usize,
) -> anyhow::Result<FlatIndexPage> {
    volume_index::flat_page(
        index,
        &FlatPageQuery {
            volume_key,
            parent_id,
            filter,
            sort,
            skip,
            limit,
            force_window: false,
            window_floor,
        },
    )?
    .with_context(|| format!("flat page should be covered for parent {parent_id}"))
}

/// Runs one query on a freshly opened index, then again on the same reader,
/// and prints both timings.
#[allow(clippy::too_many_arguments)]
fn run_and_report(
    index_path: &Path,
    volume_key: &str,
    parent_id: &str,
    label: &str,
    filter: &FlatFileFilter,
    sort: FlatSort,
    skip: usize,
    window_floor: usize,
) -> anyhow::Result<()> {
    let started = Instant::now();
    let index = volume_index::open(index_path)?;
    let page = run_query(
        &index,
        volume_key,
        parent_id,
        filter,
        sort,
        skip,
        PAGE,
        window_floor,
    )?;
    let cold_ms = ms(started);
    let started = Instant::now();
    let warm = run_query(
        &index,
        volume_key,
        parent_id,
        filter,
        sort,
        skip,
        PAGE,
        window_floor,
    )?;
    let warm_ms = ms(started);
    anyhow::ensure!(warm.total == page.total, "warm total drifted for {label}");
    println!(
        "{:<44} {:>10.1} {:>10.1} {:>9} {:>12}",
        label,
        cold_ms,
        warm_ms,
        page.items.len(),
        page.total
    );
    Ok(())
}

/// The first live directory under the volume that holds directories of its
/// own and at least a thousand files, as `(node id, path, files below)`.
fn find_deep_directory(
    index: &VolumeIndex,
    volume_key: &str,
) -> anyhow::Result<Option<(String, String, usize)>> {
    let live_directories = |parent: &str| -> anyhow::Result<Vec<FsNode>> {
        Ok(volume_index::children(index, parent)?
            .unwrap_or_default()
            .into_iter()
            .filter(|node| node.kind == NodeKind::Dir && !node.deleted)
            .collect())
    };
    for directory in live_directories(volume_key)? {
        if live_directories(&directory.id)?.is_empty() {
            continue;
        }
        let total = volume_index::flat_ext_counts(index, volume_key, &directory.id)?
            .map(|counts| counts.total)
            .unwrap_or(0);
        if total >= 1000 {
            return Ok(Some((
                directory.id.clone(),
                format!("/{}", directory.name),
                total as usize,
            )));
        }
    }
    Ok(None)
}

/// What `commands::filesystem::filesystem_flat::page_from_rows` does with
/// rows held in memory, for the comparison without an index.
fn page_from_rows(
    rows: &[FsWalkEntry],
    filter: &FlatFileFilter,
    sort: FlatSort,
    skip: usize,
    limit: usize,
) -> FsFlatPage {
    let mut kept: Vec<&FsWalkEntry> = rows
        .iter()
        .filter(|entry| flat_filter_keeps(entry, filter))
        .collect();
    kept.sort_by(|left, right| sort.compare(left, right));
    let total = kept.len() as u64;
    let items = kept.into_iter().skip(skip).take(limit).cloned().collect();
    FsFlatPage {
        items,
        total,
        truncated: false,
        unreadable: Default::default(),
    }
}
