//! Flat listings on one small volume with known answers.

use std::collections::BTreeMap;

use super::test_support::build_test_index;
use super::{
    flat_ext_counts, flat_page, open, FlatExtCounts, FlatIndexPage, FlatPageQuery, IndexReader,
};
use crate::core::catalog::flat_query::{
    flat_filter_keeps, FlatFileFilter, FlatSizeMod, FlatSort, FlatSortKey, FlatTimeRange,
};
use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
use crate::core::filesystem::tree::fs_tree::{FsNode, FsWalkEntry, Mactb, NodeKind};

struct Seed {
    parent: &'static str,
    id: &'static str,
    name: &'static str,
    path: &'static str,
    kind: NodeKind,
    size: u64,
    deleted: bool,
    inode: Option<u64>,
    modified: Option<&'static str>,
    created: Option<&'static str>,
    birth: Option<&'static str>,
    link_target: Option<&'static str>,
}

const fn file(
    parent: &'static str,
    id: &'static str,
    name: &'static str,
    path: &'static str,
    size: u64,
    modified: Option<&'static str>,
) -> Seed {
    Seed {
        parent,
        id,
        name,
        path,
        kind: NodeKind::File,
        size,
        deleted: false,
        inode: Some(7),
        modified,
        created: None,
        birth: None,
        link_target: None,
    }
}

fn seeds() -> Vec<Seed> {
    vec![
        Seed {
            kind: NodeKind::Dir,
            ..file("part:0", "d-docs", "Docs", "/Docs", 0, None)
        },
        Seed {
            kind: NodeKind::Dir,
            deleted: true,
            ..file("part:0", "d-gone", "gone", "/gone", 0, None)
        },
        // A deleted directory whose child is in the index: it is not spliced
        // in live, and does not make the listing a window.
        Seed {
            kind: NodeKind::Dir,
            deleted: true,
            ..file("part:0", "d-dead", "dead", "/dead", 0, None)
        },
        file("d-dead", "f9", "x.txt", "/dead/x.txt", 0, None),
        Seed {
            created: Some("2026-02-01T00:00:00Z"),
            ..file(
                "part:0",
                "f1",
                "Report.PDF",
                "/Report.PDF",
                2048,
                Some("2026-03-02T10:20:30.500Z"),
            )
        },
        Seed {
            inode: None,
            birth: Some("2025-12-31T23:00:00Z"),
            ..file(
                "part:0",
                "f2",
                "notes.txt",
                "/notes.txt",
                10,
                Some("2026-01-01T00:00:00Z"),
            )
        },
        file("part:0", "f3", "file-10.log", "/file-10.log", 512, None),
        Seed {
            inode: Some(99),
            ..file("part:0", "f4", "file-2.log", "/file-2.log", 1024, None)
        },
        Seed {
            kind: NodeKind::Symlink,
            link_target: Some("/etc/Target"),
            ..file("part:0", "s1", "link", "/link", 0, None)
        },
        file(
            "d-docs",
            "f5",
            "Evidence.docx",
            "/Docs/Evidence.docx",
            4096,
            Some("2026-03-02T23:59:59.900Z"),
        ),
        file("d-docs", "f6", "a.PNG", "/Docs/a.PNG", 300, None),
        file("d-docs", "f7", "README", "/Docs/README", 5, None),
        Seed {
            deleted: true,
            ..file("d-docs", "f8", "x.tmp", "/Docs/x.tmp", 7, None)
        },
    ]
}

fn seeded_entries() -> Vec<SnapshotEntry> {
    seeds()
        .into_iter()
        .map(|seed| SnapshotEntry {
            parent: seed.parent.to_string(),
            node: FsNode {
                id: seed.id.to_string(),
                name: seed.name.to_string(),
                parent_id: Some(seed.parent.to_string()),
                kind: seed.kind,
                size: seed.size,
                deleted: seed.deleted,
                inode: seed.inode,
                timestamps: Mactb {
                    modified: seed.modified.map(str::to_string),
                    accessed: None,
                    created: seed.created.map(str::to_string),
                    mft_changed: None,
                    birth: seed.birth.map(str::to_string),
                },
                link_target: seed.link_target.map(str::to_string),
                has_snapshot: false,
            },
            path: seed.path.to_string(),
        })
        .collect()
}

/// The seeded `part:0` index, with the directory that holds its file.
fn seeded() -> (tempfile::TempDir, IndexReader) {
    let directory = tempfile::tempdir().expect("tempdir");
    let index = open(&build_test_index(
        directory.path(),
        "part:0",
        &seeded_entries(),
    ))
    .expect("open");
    (directory, index)
}

fn run(
    index: &IndexReader,
    parent_id: &str,
    filter: &FlatFileFilter,
    sort: FlatSort,
    skip: usize,
    limit: usize,
) -> Option<FlatIndexPage> {
    flat_page(
        index,
        &FlatPageQuery {
            volume_key: "part:0",
            parent_id,
            filter,
            sort,
            skip,
            limit,
            force_window: false,
            window_floor: 0,
        },
    )
    .expect("flat page")
}

fn ids(page: &FlatIndexPage) -> Vec<&str> {
    page.items.iter().map(|e| e.node.id.as_str()).collect()
}

#[test]
fn subtree_scope_pages_directly_and_strips_prefix() {
    let (_directory, index) = seeded();
    let page = run(
        &index,
        "d-docs",
        &FlatFileFilter::default(),
        FlatSort::default(),
        1,
        2,
    )
    .expect("covered");
    // Below Docs in natural order: Evidence.docx, README, a.PNG, x.tmp;
    // skip 1, take 2.
    assert_eq!(ids(&page), vec!["f7", "f6"]);
    assert_eq!(page.total, 4);
    assert!(!page.windowed);
    assert!(page.deleted_dirs.is_empty());
    let paths: Vec<&str> = page.items.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["/README", "/a.PNG"]);
}

#[test]
fn volume_scope_with_deleted_dirs_returns_window_and_reports_them() {
    let (_directory, index) = seeded();
    let page = run(
        &index,
        "part:0",
        &FlatFileFilter::default(),
        FlatSort::default(),
        2,
        3,
    )
    .expect("covered");
    assert!(page.windowed);
    assert_eq!(page.total, 10);
    // The window is the first skip + limit = 5 rows: files before symlinks,
    // names in natural order.
    assert_eq!(ids(&page), vec!["f5", "f7", "f1", "f6", "f4"]);
    // The child of d-dead is in the index, so only d-gone is spliced in.
    assert_eq!(
        page.deleted_dirs,
        vec![("d-gone".to_string(), "/gone".to_string())]
    );
}

#[test]
fn window_floor_bounds_the_window_from_below() {
    let (_directory, index) = seeded();
    // The volume is a window because of d-gone; with a floor of 2 it runs
    // from row 2 of the order to skip + limit.
    let page = flat_page(
        &index,
        &FlatPageQuery {
            volume_key: "part:0",
            parent_id: "part:0",
            filter: &FlatFileFilter::default(),
            sort: FlatSort::default(),
            skip: 4,
            limit: 2,
            force_window: false,
            window_floor: 2,
        },
    )
    .expect("flat page")
    .expect("covered");
    assert!(page.windowed);
    // The order is f5 f7 f1 f6 f4 f3 f2 f8 f9 s1; rows [2, 6) of it.
    assert_eq!(ids(&page), vec!["f1", "f6", "f4", "f3"]);
    assert_eq!(page.total, 10);
}

#[test]
fn short_pages_and_pages_past_the_end_report_the_total() {
    let (_directory, index) = seeded();
    // Below Docs the order is f5 f7 f6 f8: skip 3, take 10 leaves one row.
    let tail = run(
        &index,
        "d-docs",
        &FlatFileFilter::default(),
        FlatSort::default(),
        3,
        10,
    )
    .expect("covered");
    assert_eq!(ids(&tail), vec!["f8"]);
    assert_eq!(tail.total, 4);
    // The window [8, 13) of the volume holds its last two rows.
    let window = flat_page(
        &index,
        &FlatPageQuery {
            volume_key: "part:0",
            parent_id: "part:0",
            filter: &FlatFileFilter::default(),
            sort: FlatSort::default(),
            skip: 8,
            limit: 5,
            force_window: false,
            window_floor: 8,
        },
    )
    .expect("flat page")
    .expect("covered");
    assert!(window.windowed);
    assert_eq!(ids(&window), vec!["f9", "s1"]);
    assert_eq!(window.total, 10);

    let beyond = run(
        &index,
        "d-docs",
        &FlatFileFilter::default(),
        FlatSort::default(),
        100,
        10,
    )
    .expect("covered");
    assert!(beyond.items.is_empty());
    assert_eq!(beyond.total, 4);
}

#[test]
fn keyword_matches_name_or_path_and_glob_matches_name() {
    let (_directory, index) = seeded();
    let listed = |filter: FlatFileFilter| {
        run(
            &index,
            "part:0",
            &filter.normalized(),
            FlatSort::default(),
            0,
            50,
        )
        .expect("covered")
    };
    let by_name = listed(FlatFileFilter {
        keyword: Some("evi".into()),
        ..FlatFileFilter::default()
    });
    assert_eq!(ids(&by_name), vec!["f5"]);
    let by_path = listed(FlatFileFilter {
        keyword: Some("DOCS".into()),
        ..FlatFileFilter::default()
    });
    assert_eq!(by_path.total, 4);
    let glob = listed(FlatFileFilter {
        name_query: Some("file-?.log".into()),
        ..FlatFileFilter::default()
    });
    assert_eq!(ids(&glob), vec!["f4"]);
}

#[test]
fn path_queries_read_paths_relative_to_the_start() {
    let (_directory, index) = seeded();
    let listed = |parent: &str, query: &str| {
        run(
            &index,
            parent,
            &FlatFileFilter {
                path_query: Some(query.into()),
                ..FlatFileFilter::default()
            }
            .normalized(),
            FlatSort::default(),
            0,
            50,
        )
        .expect("covered")
    };
    assert_eq!(listed("part:0", "/docs/").total, 4);
    assert_eq!(ids(&listed("d-docs", "/evi")), vec!["f5"]);
    assert_eq!(ids(&listed("d-docs", "readme")), vec!["f7"]);
    // Below Docs no path holds the name of Docs itself.
    assert_eq!(listed("d-docs", "docs").total, 0);
}

#[test]
fn time_range_uses_display_seconds_with_inclusive_bounds() {
    let (_directory, index) = seeded();
    let modified_within = |from: &str, to: &str| {
        run(
            &index,
            "part:0",
            &FlatFileFilter {
                time_modified: Some(FlatTimeRange {
                    from: Some(from.into()),
                    to: Some(to.into()),
                }),
                ..FlatFileFilter::default()
            },
            FlatSort::default(),
            0,
            50,
        )
        .expect("covered")
    };
    let same_second = modified_within("2026-03-02 10:20:30", "2026-03-02 10:20:30");
    assert_eq!(ids(&same_second), vec!["f1"]);
    // 23:59:59.900 of f5 lies within the inclusive upper bound; rows without
    // a modification time are left out.
    let whole_day = modified_within("2026-03-02 00:00:00", "2026-03-02 23:59:59");
    assert_eq!(ids(&whole_day), vec!["f5", "f1"]);
}

#[test]
fn deleted_size_and_category_filters() {
    let (_directory, index) = seeded();
    let listed = |filter: FlatFileFilter| {
        run(&index, "part:0", &filter, FlatSort::default(), 0, 50).expect("covered")
    };
    let deleted = listed(FlatFileFilter {
        deleted: Some(true),
        ..FlatFileFilter::default()
    });
    assert_eq!(ids(&deleted), vec!["f8"]);
    let sized = listed(FlatFileFilter {
        size_ge: Some(1024),
        size_le: Some(2048),
        size_mod: Some(FlatSizeMod {
            divisor: 512,
            remainder: 0,
        }),
        ..FlatFileFilter::default()
    });
    assert_eq!(ids(&sized), vec!["f1", "f4"]);
    let mapped: Vec<String> = ["pdf", "png", "docx", "txt", "log", "tmp"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let pictures_and_pdf = listed(FlatFileFilter {
        extensions: vec!["pdf".into(), "png".into()],
        ..FlatFileFilter::default()
    });
    assert_eq!(ids(&pictures_and_pdf), vec!["f1", "f6"]);
    // README has no extension and the symlink `link` none either: both are
    // "other".
    let others = listed(FlatFileFilter {
        other_category_exts: mapped.clone(),
        ..FlatFileFilter::default()
    });
    assert_eq!(ids(&others), vec!["f7", "s1"]);
    let both = listed(FlatFileFilter {
        extensions: vec!["pdf".into()],
        other_category_exts: mapped,
        ..FlatFileFilter::default()
    });
    assert_eq!(both.total, 3);
}

#[test]
fn ext_counts_histogram_counts_files_only() {
    let (_directory, index) = seeded();
    let root = flat_ext_counts(&index, "part:0", "part:0")
        .expect("counts")
        .expect("covered");
    let expected: BTreeMap<String, u64> = [
        ("", 1),
        ("docx", 1),
        ("log", 2),
        ("pdf", 1),
        ("png", 1),
        ("tmp", 1),
        ("txt", 2),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    assert_eq!(
        root,
        FlatExtCounts {
            counts: expected,
            total: 9,
            deleted_dirs: vec![("d-gone".to_string(), "/gone".to_string())],
        }
    );
    let docs = flat_ext_counts(&index, "part:0", "d-docs")
        .expect("counts")
        .expect("covered");
    assert_eq!(docs.total, 4);
    assert!(docs.deleted_dirs.is_empty());
}

#[test]
fn uncovered_scopes_fall_back_with_none() {
    let (_directory, index) = seeded();
    let empty = FlatFileFilter::default();
    // A deleted directory is never expanded, whether or not rows are listed
    // under it; an unknown id and a file cover nothing.
    for parent in ["d-gone", "d-dead", "nope", "f1"] {
        assert!(
            run(&index, parent, &empty, FlatSort::default(), 0, 10).is_none(),
            "{parent}"
        );
    }
    // The image root stands for the volume a listing is asked of.
    assert_eq!(
        run(&index, "root", &empty, FlatSort::default(), 0, 100)
            .expect("covered")
            .total,
        10
    );
}

/// The index against the predicate and the comparator that define a flat
/// listing: for every filter and order, the same rows in the same order.
#[test]
fn the_index_follows_the_predicate_and_the_comparator() {
    let (_directory, index) = seeded();
    let memory: Vec<FsWalkEntry> = seeded_entries()
        .into_iter()
        .map(|entry| FsWalkEntry {
            node: entry.node,
            path: entry.path,
        })
        .collect();
    let filters = vec![
        FlatFileFilter::default(),
        FlatFileFilter {
            keyword: Some("o".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            ext_query: Some("p".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            kind_query: Some("符号".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            kind_query: Some("symbolic".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            kind_query: Some("FILE".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            kind_query: Some("unallocated".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            link_query: Some("target".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            inode_query: Some("9".into()),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            deleted: Some(false),
            size_ge: Some(6),
            ..FlatFileFilter::default()
        },
        FlatFileFilter {
            time_created: Some(FlatTimeRange {
                from: Some("2025-12-31 00:00:00".into()),
                to: None,
            }),
            ..FlatFileFilter::default()
        },
    ];
    let sorts = std::iter::once(FlatSort::default()).chain(
        [
            FlatSortKey::Kind,
            FlatSortKey::Name,
            FlatSortKey::Ext,
            FlatSortKey::Size,
            FlatSortKey::Created,
            FlatSortKey::Accessed,
            FlatSortKey::Modified,
            FlatSortKey::Link,
            FlatSortKey::Inode,
            FlatSortKey::Path,
            FlatSortKey::Deleted,
        ]
        .into_iter()
        .flat_map(|key| {
            [
                FlatSort {
                    key: Some(key),
                    desc: false,
                },
                FlatSort {
                    key: Some(key),
                    desc: true,
                },
            ]
        }),
    );
    for sort in sorts {
        for filter in &filters {
            let filter = filter.clone().normalized();
            let mut expected: Vec<&FsWalkEntry> = memory
                .iter()
                .filter(|entry| flat_filter_keeps(entry, &filter))
                .collect();
            expected.sort_by(|left, right| sort.compare(left, right));
            let expected_ids: Vec<&str> = expected.iter().map(|e| e.node.id.as_str()).collect();
            let page = run(&index, "part:0", &filter, sort, 0, 100).expect("covered");
            assert_eq!(ids(&page), expected_ids, "sort={sort:?} filter={filter:?}");
            assert_eq!(page.total, expected_ids.len() as u64);
            // A one-row page reports the same total.
            let counted = run(&index, "part:0", &filter, sort, 0, 1).expect("covered");
            assert_eq!(
                counted.total,
                expected_ids.len() as u64,
                "sort={sort:?} filter={filter:?}"
            );
        }
    }
}
