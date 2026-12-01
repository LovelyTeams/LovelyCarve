//! Runs the same queries on the SQLite index and on the columnar index of
//! one snapshot, and reports whether they agree and how long each takes.
//!
//! ```text
//! just run-example-fast compare_volume_index --snapshot-path <tree.dirz> --out-dir <directory>
//! ```
//!
//! Both indexes are built in the output directory unless they are already
//! there from an earlier run. Each query opens its index anew, as the
//! commands do, and reports the best of three runs. Flat listings below a
//! directory that test paths are not compared: the SQLite index tests the
//! path within the volume, the columnar one the path relative to the start.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Context;
use lovelycarve_lib::core::catalog::directory_query::{self, DirectoryQuery};
use lovelycarve_lib::core::catalog::filedb::filedb_flat::{self, FlatPageQuery};
use lovelycarve_lib::core::catalog::filedb::filedb_query::{self, FileFilter};
use lovelycarve_lib::core::catalog::filedb::filedb_store::{self, IndexSource};
use lovelycarve_lib::core::catalog::filedb::{filedb_file, filedb_subtree};
use lovelycarve_lib::core::catalog::flat_query::{FlatFileFilter, FlatSort, FlatSortKey};
use lovelycarve_lib::core::catalog::snapshot::volume_snapshot::load_snapshot_header;
use lovelycarve_lib::core::catalog::volume_index as bridge;
use lovelycarve_lib::core::filesystem::meta_addr;
use serde::Serialize;
use serde_json::{json, Value};
use volume_index::VolumeIndex;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Comparison {
    query: String,
    sqlite_ms: f64,
    columnar_ms: f64,
    /// Items the columnar index returned.
    items: usize,
    /// Whether both gave the same result; `None` where they read paths
    /// differently on purpose.
    same: Option<bool>,
    /// For results that differ: whether they list the same node ids in the
    /// same order. Rows sharing a node id (the names of one hard-linked
    /// file) tie in every order, and neither index promises which name
    /// comes first.
    same_ids: Option<bool>,
    /// The first position at which the node ids differ.
    first_difference: Option<String>,
}

/// The node ids a result lists, in order.
fn ids_of(result: &Value) -> Vec<&str> {
    let items = match result {
        Value::Array(items) => items.as_slice(),
        Value::Object(fields) => fields
            .get("items")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice),
        _ => &[],
    };
    items
        .iter()
        .filter_map(|item| {
            item.pointer("/node/id")
                .or_else(|| item.get("nid"))
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
        })
        .collect()
}

fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

/// The result of `run` and the shortest of three runs.
fn timed(mut run: impl FnMut() -> anyhow::Result<Value>) -> anyhow::Result<(Value, f64)> {
    let mut best = f64::MAX;
    let mut result = Value::Null;
    for _ in 0..3 {
        let started = Instant::now();
        result = run()?;
        best = best.min(millis(started));
    }
    Ok((result, best))
}

fn items_of(result: &Value) -> usize {
    match result {
        Value::Array(items) => items.len(),
        Value::Object(fields) => fields
            .get("items")
            .and_then(Value::as_array)
            .map_or(fields.len(), Vec::len),
        _ => 0,
    }
}

struct Indexes<'a> {
    sqlite: &'a Path,
    columnar: &'a Path,
    volume_key: &'a str,
    comparisons: Vec<Comparison>,
}

impl Indexes<'_> {
    fn compare(
        &mut self,
        query: &str,
        comparable: bool,
        sqlite: impl FnMut() -> anyhow::Result<Value>,
        columnar: impl FnMut() -> anyhow::Result<Value>,
    ) -> anyhow::Result<()> {
        let (expected, sqlite_ms) = timed(sqlite).with_context(|| format!("sqlite: {query}"))?;
        let (actual, columnar_ms) =
            timed(columnar).with_context(|| format!("columnar: {query}"))?;
        let same = comparable.then(|| expected == actual);
        let (expected_ids, actual_ids) = (ids_of(&expected), ids_of(&actual));
        let differs_at = expected_ids
            .iter()
            .zip(&actual_ids)
            .position(|(left, right)| left != right);
        self.comparisons.push(Comparison {
            query: query.to_string(),
            sqlite_ms,
            columnar_ms,
            items: items_of(&actual),
            same,
            same_ids: (same == Some(false)).then(|| expected_ids == actual_ids),
            first_difference: differs_at.filter(|_| same == Some(false)).map(|at| {
                format!(
                    "at {at}: sqlite {} / columnar {}",
                    expected_ids[at], actual_ids[at]
                )
            }),
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn flat(
        &mut self,
        query: &str,
        comparable: bool,
        parent: &str,
        filter: &FlatFileFilter,
        sort: FlatSort,
        skip: usize,
        limit: usize,
    ) -> anyhow::Result<()> {
        let (sqlite, columnar, volume_key) = (self.sqlite, self.columnar, self.volume_key);
        let request = FlatPageQuery {
            index: sqlite,
            volume_key,
            parent_id: parent,
            filter,
            sort,
            skip,
            limit,
            force_window: false,
            window_floor: 0,
        };
        let shape = |page: Option<filedb_flat::FlatIndexPage>| -> anyhow::Result<Value> {
            Ok(match page {
                None => Value::Null,
                Some(page) => json!({
                    "items": serde_json::to_value(page.items)?,
                    "total": page.total,
                    "deletedDirs": page.deleted_dirs,
                    "windowed": page.windowed,
                }),
            })
        };
        self.compare(
            query,
            comparable,
            || {
                shape(filedb_flat::flat_page(FlatPageQuery {
                    index: request.index,
                    volume_key: request.volume_key,
                    parent_id: request.parent_id,
                    filter: request.filter,
                    sort: request.sort,
                    skip: request.skip,
                    limit: request.limit,
                    force_window: request.force_window,
                    window_floor: request.window_floor,
                })?)
            },
            || {
                let index = bridge::open(columnar)?;
                shape(bridge::flat_page(&index, &request)?)
            },
        )
    }

    fn directory(
        &mut self,
        query: &str,
        parent: &str,
        request: &DirectoryQuery,
        pages: usize,
    ) -> anyhow::Result<()> {
        let (sqlite, columnar) = (self.sqlite, self.columnar);
        // Follows the cursors for `pages` pages of 200 rows.
        fn follow(
            pages: usize,
            mut page: impl FnMut(Option<&str>) -> anyhow::Result<Option<filedb_query::NodePage>>,
        ) -> anyhow::Result<Value> {
            let mut cursor: Option<String> = None;
            let mut items = Vec::new();
            let mut total = None;
            for _ in 0..pages {
                let Some(next) = page(cursor.as_deref())? else {
                    return Ok(Value::Null);
                };
                total = next.total;
                items.extend(next.items);
                cursor = next.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            Ok(json!({ "items": serde_json::to_value(items)?, "total": total }))
        }
        self.compare(
            query,
            true,
            || {
                follow(pages, |cursor| {
                    directory_query::indexed_page(sqlite, parent, request, cursor, 200)
                })
            },
            || {
                let index = bridge::open(columnar)?;
                follow(pages, |cursor| {
                    bridge::indexed_page(&index, parent, request, cursor, 200)
                })
            },
        )
    }
}

fn sort(key: FlatSortKey, desc: bool) -> FlatSort {
    FlatSort {
        key: Some(key),
        desc,
    }
}

fn run(indexes: &mut Indexes<'_>, index: &VolumeIndex) -> anyhow::Result<()> {
    let (sqlite, columnar) = (indexes.sqlite, indexes.columnar);
    let root = indexes.volume_key.to_string();
    // The directory with the most children, and a deep system directory.
    let mut biggest = (0u32, 0u32);
    for row in 0..index.row_count() {
        if let Some(stats) = index.dir_stats(row) {
            if index.is_walked(row)? && stats.children > biggest.1 {
                biggest = (row, stats.children);
            }
        }
    }
    let biggest_id = index.nid(biggest.0)?.to_string();
    let system = bridge::node_row_by_path(index, "/Windows/System32")?.map(|row| row.nid);
    let none = FlatFileFilter::default();
    let keyword = |text: &str| {
        FlatFileFilter {
            keyword: Some(text.to_string()),
            ..Default::default()
        }
        .normalized()
    };
    let named = |text: &str| {
        FlatFileFilter {
            name_query: Some(text.to_string()),
            ..Default::default()
        }
        .normalized()
    };

    indexes.flat(
        "flat: volume, first page",
        true,
        &root,
        &none,
        FlatSort::default(),
        0,
        100,
    )?;
    indexes.flat(
        "flat: volume, page at 500,000",
        true,
        &root,
        &none,
        FlatSort::default(),
        500_000,
        100,
    )?;
    for (label, key, desc) in [
        ("name", FlatSortKey::Name, false),
        ("size, descending", FlatSortKey::Size, true),
        ("modified", FlatSortKey::Modified, false),
        ("created, descending", FlatSortKey::Created, true),
        ("extension", FlatSortKey::Ext, false),
        ("path", FlatSortKey::Path, false),
        ("inode, descending", FlatSortKey::Inode, true),
        ("deleted, descending", FlatSortKey::Deleted, true),
    ] {
        indexes.flat(
            &format!("flat: volume by {label}"),
            true,
            &root,
            &none,
            sort(key, desc),
            0,
            100,
        )?;
    }
    for text in ["windows", "nasl", "kernel32", "/users/"] {
        indexes.flat(
            &format!("flat: volume, keyword {text:?}"),
            true,
            &root,
            &keyword(text),
            FlatSort::default(),
            0,
            100,
        )?;
    }
    indexes.flat(
        "flat: volume, name *.dll",
        true,
        &root,
        &named("*.dll"),
        FlatSort::default(),
        0,
        100,
    )?;
    indexes.flat(
        "flat: volume, name *.dll by size",
        true,
        &root,
        &named("*.dll"),
        sort(FlatSortKey::Size, true),
        200,
        100,
    )?;
    let filtered = FlatFileFilter {
        deleted: Some(false),
        size_ge: Some(1 << 20),
        extensions: vec!["exe".into(), "dll".into(), "sys".into()],
        ..Default::default()
    }
    .normalized();
    indexes.flat(
        "flat: volume, live exe/dll/sys over 1 MiB",
        true,
        &root,
        &filtered,
        sort(FlatSortKey::Size, true),
        0,
        100,
    )?;
    let modified = FlatFileFilter {
        time_modified: Some(lovelycarve_lib::core::catalog::flat_query::FlatTimeRange {
            from: Some("2024-01-01 00:00:00".into()),
            to: Some("2024-12-31 23:59:59".into()),
        }),
        ..Default::default()
    }
    .normalized();
    indexes.flat(
        "flat: volume, modified in 2024",
        true,
        &root,
        &modified,
        sort(FlatSortKey::Modified, false),
        0,
        100,
    )?;

    for (label, start) in [
        ("biggest directory", Some(&biggest_id)),
        ("System32", system.as_ref()),
    ] {
        let Some(start) = start else {
            continue;
        };
        indexes.flat(
            &format!("flat: {label}, first page"),
            true,
            start,
            &none,
            FlatSort::default(),
            0,
            100,
        )?;
        indexes.flat(
            &format!("flat: {label}, by size"),
            true,
            start,
            &none,
            sort(FlatSortKey::Size, true),
            0,
            100,
        )?;
        indexes.flat(
            &format!("flat: {label}, name *.dll"),
            true,
            start,
            &named("*.dll"),
            FlatSort::default(),
            0,
            100,
        )?;
        // Reads a path: relative to the start in one index, within the
        // volume in the other.
        indexes.flat(
            &format!("flat: {label}, keyword \"driver\""),
            false,
            start,
            &keyword("driver"),
            FlatSort::default(),
            0,
            100,
        )?;
        indexes.compare(
            &format!("extension counts: {label}"),
            true,
            || {
                Ok(serde_json::to_value(
                    filedb_flat::flat_ext_counts(sqlite, &root, start)?
                        .map(|counts| (counts.counts, counts.total, counts.deleted_dirs)),
                )?)
            },
            || {
                let index = bridge::open(columnar)?;
                Ok(serde_json::to_value(
                    bridge::flat_ext_counts(&index, &root, start)?
                        .map(|counts| (counts.counts, counts.total, counts.deleted_dirs)),
                )?)
            },
        )?;
    }
    indexes.compare(
        "extension counts: volume",
        true,
        || {
            Ok(serde_json::to_value(
                filedb_flat::flat_ext_counts(sqlite, &root, &root)?
                    .map(|counts| (counts.counts, counts.total, counts.deleted_dirs)),
            )?)
        },
        || {
            let index = bridge::open(columnar)?;
            Ok(serde_json::to_value(
                bridge::flat_ext_counts(&index, &root, &root)?
                    .map(|counts| (counts.counts, counts.total, counts.deleted_dirs)),
            )?)
        },
    )?;

    let plain = DirectoryQuery::default();
    indexes.directory("directory: biggest, 3 pages", &biggest_id, &plain, 3)?;
    indexes.directory("directory: biggest, 60 pages", &biggest_id, &plain, 60)?;
    indexes.directory(
        "directory: biggest by size, descending",
        &biggest_id,
        &DirectoryQuery {
            sort: Some(FlatSortKey::Size),
            descending: true,
            ..Default::default()
        },
        3,
    )?;
    indexes.directory(
        "directory: biggest, name filter",
        &biggest_id,
        &DirectoryQuery {
            filter: named("*10*"),
            ..Default::default()
        },
        3,
    )?;
    indexes.directory(
        "directory: top level, empty directories hidden",
        &root,
        &DirectoryQuery {
            hide_empty_dirs: true,
            ..Default::default()
        },
        3,
    )?;
    if let Some(system) = &system {
        indexes.directory(
            "directory: System32 by modified",
            system,
            &DirectoryQuery {
                sort: Some(FlatSortKey::Modified),
                ..Default::default()
            },
            5,
        )?;
    }

    // Lookups in bulk.
    let directories: Vec<String> = index
        .directories_in(0..index.row_count())
        .iter()
        .step_by(150)
        .map(|&row| index.nid(row).map(str::to_string))
        .collect::<Result<_, _>>()?;
    indexes.compare(
        &format!("child counts of {} directories", directories.len()),
        true,
        || {
            Ok(serde_json::to_value(sorted(filedb_query::child_counts(
                sqlite,
                &directories,
            )?))?)
        },
        || {
            let index = bridge::open(columnar)?;
            Ok(serde_json::to_value(sorted(bridge::child_counts(
                &index,
                &directories,
            )?))?)
        },
    )?;
    indexes.compare(
        &format!("files below {} directories", directories.len()),
        true,
        || {
            Ok(serde_json::to_value(sorted(
                filedb_subtree::subtree_has_files(sqlite, &directories)?,
            ))?)
        },
        || {
            let index = bridge::open(columnar)?;
            Ok(serde_json::to_value(sorted(bridge::subtree_has_files(
                &index,
                &directories,
            )?))?)
        },
    )?;
    let ids: Vec<String> = (0..index.row_count())
        .step_by(131)
        .map(|row| index.nid(row).map(str::to_string))
        .collect::<Result<_, _>>()?;
    indexes.compare(
        &format!("{} nodes by id", ids.len()),
        true,
        || {
            let connection = filedb_file::open_reader(sqlite)?;
            let mut rows = Vec::with_capacity(ids.len());
            for id in &ids {
                rows.push(filedb_query::node_row(&connection, id)?.map(node_row));
            }
            Ok(serde_json::to_value(rows)?)
        },
        || {
            let index = bridge::open(columnar)?;
            let mut rows = Vec::with_capacity(ids.len());
            for id in &ids {
                rows.push(bridge::node_row(&index, id)?.map(node_row));
            }
            Ok(serde_json::to_value(rows)?)
        },
    )?;
    let paths: Vec<String> = (0..index.row_count())
        .step_by(653)
        .map(|row| index.path(row))
        .collect::<Result<_, _>>()?;
    indexes.compare(
        &format!("{} nodes by path", paths.len()),
        // Several rows may share a lowercase path; either index returns one.
        false,
        || {
            let connection = filedb_file::open_reader(sqlite)?;
            let mut found = Vec::with_capacity(paths.len());
            for path in &paths {
                found.push(
                    filedb_query::node_row_by_path(&connection, path)?
                        .map(|row| row.full_path.to_lowercase()),
                );
            }
            Ok(serde_json::to_value(found)?)
        },
        || {
            let index = bridge::open(columnar)?;
            let mut found = Vec::with_capacity(paths.len());
            for path in &paths {
                found.push(
                    bridge::node_row_by_path(&index, path)?.map(|row| row.full_path.to_lowercase()),
                );
            }
            Ok(serde_json::to_value(found)?)
        },
    )?;
    let addresses: Vec<(i64, i64)> = ids
        .iter()
        .map(|id| meta_addr::classify(id).columns())
        .filter(|&address| address != (0, 0))
        .collect();
    indexes.compare(
        &format!("{} node ids by metadata address", addresses.len()),
        // Hard links share an address; either index returns one of them.
        false,
        || {
            let mut found = 0usize;
            for &(address, high) in &addresses {
                found += usize::from(
                    filedb_query::node_id_for_meta_addr(sqlite, address, high, None)?.is_some(),
                );
            }
            Ok(json!({ "found": found }))
        },
        || {
            let index = bridge::open(columnar)?;
            let mut found = 0usize;
            for &(address, high) in &addresses {
                found += usize::from(
                    bridge::node_id_for_meta_addr(&index, address, high, None)?.is_some(),
                );
            }
            Ok(json!({ "found": found }))
        },
    )?;

    for (label, filter) in [
        (
            "name contains \"kernel\"",
            FileFilter {
                name_contains: Some("kernel".into()),
                limit: 500,
                ..Default::default()
            },
        ),
        (
            "glob *.sys, files",
            FileFilter {
                name_glob: Some("*.sys".into()),
                kinds: vec!["file".into()],
                limit: 500,
                ..Default::default()
            },
        ),
        (
            "exe over 10 MiB under /Windows/",
            FileFilter {
                path_prefix: Some("/Windows/".into()),
                extensions: vec!["exe".into()],
                min_size: Some(10 << 20),
                limit: 500,
                ..Default::default()
            },
        ),
        (
            "deleted, page at 1,000",
            FileFilter {
                is_delete: Some(meta_addr::IS_DELETE_DELETED),
                limit: 500,
                offset: 1_000,
                ..Default::default()
            },
        ),
    ] {
        let filter = filter.normalized();
        indexes.compare(
            &format!("files: {label}"),
            true,
            || {
                Ok(serde_json::to_value(filedb_query::query_files(
                    sqlite, &filter,
                )?)?)
            },
            || {
                let index = bridge::open(columnar)?;
                Ok(serde_json::to_value(bridge::query_files(&index, &filter)?)?)
            },
        )?;
    }
    Ok(())
}

/// A map as a list in key order, so two maps compare as values.
fn sorted<V>(map: std::collections::HashMap<String, V>) -> Vec<(String, V)> {
    let mut list: Vec<(String, V)> = map.into_iter().collect();
    list.sort_by(|left, right| left.0.cmp(&right.0));
    list
}

fn node_row(row: filedb_query::NodeRow) -> (String, String, String, String, String) {
    (row.nid, row.pid, row.name, row.kind, row.full_path)
}

fn main() -> anyhow::Result<()> {
    let mut snapshot_path: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .with_context(|| format!("{arg} requires a value"))
        };
        match arg.as_str() {
            "--snapshot-path" => snapshot_path = Some(PathBuf::from(value()?)),
            "--out-dir" => out_dir = Some(PathBuf::from(value()?)),
            other => anyhow::bail!(
                "unknown argument {other}; usage: compare_volume_index --snapshot-path PATH --out-dir DIR"
            ),
        }
    }
    let snapshot_path = snapshot_path.context("pass --snapshot-path")?;
    let out_dir = out_dir.context("pass --out-dir")?;
    std::fs::create_dir_all(&out_dir)?;

    let header = load_snapshot_header(&snapshot_path)?;
    let image_id = header.image_id.to_string();
    let volume_key = header.volume_key.to_string();
    let source = IndexSource {
        image_id: &image_id,
        volume_key: &volume_key,
        vol_id: 0,
        built_at: &header.built_at,
        fingerprint: "comparison:unknown",
        truncated: false,
    };
    let sqlite = out_dir.join("comparison-index.db");
    let columnar = out_dir.join("comparison-index.lcx");
    if !sqlite.is_file() {
        filedb_store::build_index(&snapshot_path, &sqlite, &source, None, None)?;
    }
    if !columnar.is_file() {
        bridge::build_from_snapshot(&snapshot_path, &columnar, &source, None, None)?;
    }
    let index = bridge::open_verified(&columnar)?;

    let mut indexes = Indexes {
        sqlite: &sqlite,
        columnar: &columnar,
        volume_key: &volume_key,
        comparisons: Vec::new(),
    };
    run(&mut indexes, &index)?;
    // A result that differs only in which name of a node comes first is not
    // a difference between the indexes.
    let different: Vec<&str> = indexes
        .comparisons
        .iter()
        .filter(|comparison| comparison.same == Some(false) && comparison.same_ids != Some(true))
        .map(|comparison| comparison.query.as_str())
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "rows": index.row_count(),
            "different": different,
            "comparisons": indexes.comparisons,
        }))?
    );
    anyhow::ensure!(different.is_empty(), "{} queries differ", different.len());
    Ok(())
}
