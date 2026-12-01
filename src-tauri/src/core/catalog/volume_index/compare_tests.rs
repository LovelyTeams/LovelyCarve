//! The index-backed queries against their definitions.
//!
//! One random volume is queried three ways: through the columnar index,
//! through the node-level reference (`flat_filter_keeps`, `FlatSort::compare`
//! and `directory_query::memory_page`), and through the SQLite index it
//! replaces. The reference defines the result; the SQLite index gives the
//! same result wherever both read a path the same way.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::PathBuf;

use volume_index::{IndexBuilder, VolumeIndex};

use super::test_support::build_columnar_index;
use super::{
    directory, finish_index, flat, identity_of, lookup, push_entry, FileScope, IndexReader,
};
use crate::core::catalog::directory_query::{self, DirectoryQuery};
use crate::core::catalog::filedb::filedb_flat::{
    self, FlatExtCounts, FlatIndexPage, FlatPageQuery,
};
use crate::core::catalog::filedb::filedb_query::{self, FileFilter};
use crate::core::catalog::filedb::filedb_store::test_support::{build_test_index, header, source};
use crate::core::catalog::filedb::{filedb_file, filedb_subtree};
use crate::core::catalog::flat_query::{
    flat_filter_keeps, FlatFileFilter, FlatSizeMod, FlatSort, FlatSortKey, FlatTimeRange,
};
use crate::core::catalog::snapshot::volume_snapshot::{SnapshotEntry, VolumeSnapshot};
use crate::core::filesystem::meta_addr;
use crate::core::filesystem::tree::fs_tree::{FsNode, FsWalkEntry, Mactb, NodeKind};

const ROOT: &str = "part:0";

/// splitmix64: a deterministic pseudo-random stream.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn one_in(&mut self, bound: usize) -> bool {
        self.below(bound) == 0
    }
}

/// A timestamp as the adapters spell it, with zero to nine fraction digits.
fn stamp(sequence: &mut Sequence) -> String {
    let fraction = ["", ".500", ".250000", ".123456700"][sequence.below(4)];
    format!(
        "20{:02}-{:02}-{:02}T{:02}:{:02}:{:02}{fraction}+00:00",
        18 + sequence.below(8),
        1 + sequence.below(12),
        1 + sequence.below(28),
        sequence.below(24),
        sequence.below(60),
        sequence.below(60),
    )
}

fn stamps(sequence: &mut Sequence) -> Mactb {
    let mut pick = |one_in: usize| (!sequence.one_in(one_in)).then(|| stamp(sequence));
    let created = pick(3);
    Mactb {
        modified: pick(5),
        accessed: pick(2),
        mft_changed: pick(2),
        birth: if created.is_none() { pick(2) } else { pick(4) },
        created,
    }
}

struct Directory {
    id: String,
    path: String,
    live: bool,
    listing: Vec<SnapshotEntry>,
    below: Vec<usize>,
}

/// A volume in the order a walk emits it, one listing after another. It has
/// what the queries treat specially: names that only a natural order sorts,
/// mixed case, deleted files, deleted directories with and without listed
/// rows, symlinks, unallocated spans, named streams (whose path does not end
/// in their name) and path-addressed files. Node ids are unique, and so are
/// the lowercase names within a directory.
fn random_volume(seed: u64, directory_count: usize, file_count: usize) -> Vec<SnapshotEntry> {
    const STEMS: &[&str] = &[
        "file-", "File ", "IMG_", "report", "Report", "数据", "证据", "notes", "a", "Z",
    ];
    const EXTENSIONS: &[&str] = &[
        ".txt", ".TXT", ".pdf", ".Jpg", ".tar.gz", ".log", ".数据", "",
    ];
    let mut sequence = Sequence(seed);
    let mut directories = vec![Directory {
        id: ROOT.into(),
        path: String::new(),
        live: true,
        listing: Vec::new(),
        below: Vec::new(),
    }];
    let live_directory = |sequence: &mut Sequence, directories: &[Directory]| loop {
        let pick = sequence.below(directories.len());
        if directories[pick].live {
            return pick;
        }
    };
    let mut record = 100u64;
    let node =
        |record: u64, parent: &str, name: &str, kind: NodeKind, sequence: &mut Sequence| FsNode {
            id: format!("ntfs:{ROOT}:{record}"),
            name: name.to_string(),
            parent_id: Some(parent.to_string()),
            kind,
            size: if kind == NodeKind::Dir {
                0
            } else if sequence.one_in(4) {
                512 * sequence.below(64) as u64
            } else {
                sequence.below(900_000) as u64
            },
            deleted: false,
            inode: (!sequence.one_in(9)).then_some(record),
            timestamps: stamps(sequence),
            link_target: None,
            has_snapshot: false,
        };

    for number in 0..directory_count {
        let parent = live_directory(&mut sequence, &directories);
        record += 1;
        let name = format!("{}{number}", STEMS[sequence.below(STEMS.len())]);
        let mut entry = SnapshotEntry {
            parent: directories[parent].id.clone(),
            path: format!("{}/{name}", directories[parent].path),
            node: node(
                record,
                &directories[parent].id,
                &name,
                NodeKind::Dir,
                &mut sequence,
            ),
        };
        // Deleted directories are listed and never expanded.
        entry.node.deleted = sequence.one_in(12);
        let created = Directory {
            id: entry.node.id.clone(),
            path: entry.path.clone(),
            live: !entry.node.deleted,
            listing: Vec::new(),
            below: Vec::new(),
        };
        let index = directories.len();
        directories[parent].listing.push(entry);
        directories[parent].below.push(index);
        directories.push(created);
    }
    // One deleted directory whose row is listed all the same.
    if let Some(index) = directories.iter().position(|directory| !directory.live) {
        record += 1;
        let entry = SnapshotEntry {
            parent: directories[index].id.clone(),
            path: format!("{}/left behind.txt", directories[index].path),
            node: node(
                record,
                &directories[index].id,
                "left behind.txt",
                NodeKind::File,
                &mut sequence,
            ),
        };
        directories[index].listing.push(entry);
    }

    for number in 0..file_count {
        let parent = live_directory(&mut sequence, &directories);
        record += 1;
        let name = format!(
            "{}{number}{}",
            STEMS[sequence.below(STEMS.len())],
            EXTENSIONS[sequence.below(EXTENSIONS.len())]
        );
        let path = format!("{}/{name}", directories[parent].path);
        let mut entry = SnapshotEntry {
            parent: directories[parent].id.clone(),
            path: path.clone(),
            node: node(
                record,
                &directories[parent].id,
                &name,
                NodeKind::File,
                &mut sequence,
            ),
        };
        entry.node.deleted = sequence.one_in(12);
        match sequence.below(40) {
            0 | 1 => {
                entry.node.kind = NodeKind::Symlink;
                entry.node.link_target = Some(format!("/etc/Target{number}"));
            }
            2 => {
                entry.node.kind = NodeKind::Unallocated;
                entry.node.id = format!("unalloc:{ROOT}:{:#x}:{:#x}", record * 4096, 4096);
                entry.node.inode = None;
            }
            3 => entry.node.id = format!("fat:{ROOT}:{path}"),
            _ => {}
        }
        let stream = (entry.node.kind == NodeKind::File && sequence.one_in(25)).then(|| {
            let mut stream = SnapshotEntry {
                parent: directories[parent].id.clone(),
                path: format!("{path}:s"),
                node: node(
                    record,
                    &entry.node.id,
                    &format!("{name}:s (数据流)"),
                    NodeKind::File,
                    &mut sequence,
                ),
            };
            stream.node.id = format!("ntfs-ads:{ROOT}:{record}:73");
            stream
        });
        directories[parent].listing.push(entry);
        directories[parent].listing.extend(stream);
    }

    let mut entries = Vec::new();
    let mut pending = vec![0usize];
    while let Some(index) = pending.pop() {
        let directory = &mut directories[index];
        entries.append(&mut directory.listing);
        pending.extend(directory.below.iter().copied());
    }
    entries
}

/// One volume behind both indexes and as plain entries.
struct Volume {
    _directory: tempfile::TempDir,
    sqlite: PathBuf,
    index: VolumeIndex,
    entries: Vec<SnapshotEntry>,
    snapshot: VolumeSnapshot,
}

fn volume(entries: Vec<SnapshotEntry>) -> Volume {
    let directory = tempfile::tempdir().expect("tempdir");
    let sqlite = build_test_index(directory.path(), ROOT, &entries);
    let mut builder = IndexBuilder::new(identity_of(&source(ROOT), 1024));
    for entry in &entries {
        push_entry(&mut builder, entry).expect("push");
    }
    let index = finish_index(builder, false, None)
        .expect("finish")
        .into_index()
        .expect("open");
    index.verify().expect("verify");
    Volume {
        _directory: directory,
        sqlite,
        index,
        snapshot: VolumeSnapshot::new(header(), entries.clone()),
        entries,
    }
}

impl Volume {
    /// Node ids of the live directories, the volume key first.
    fn live_directories(&self) -> Vec<String> {
        std::iter::once(ROOT.to_string())
            .chain(
                self.entries
                    .iter()
                    .filter(|entry| entry.node.kind == NodeKind::Dir && !entry.node.deleted)
                    .map(|entry| entry.node.id.clone()),
            )
            .collect()
    }

    /// The rows below `start` (the volume key, or a directory id) with their
    /// paths relative to it: what a flat listing of `start` ranges over.
    fn below(&self, start: &str) -> Vec<FsWalkEntry> {
        let start_path = self
            .entries
            .iter()
            .find(|entry| entry.node.id == start)
            .map_or("", |entry| entry.path.as_str());
        let mut by_parent: HashMap<&str, Vec<&SnapshotEntry>> = HashMap::new();
        for entry in &self.entries {
            by_parent.entry(&entry.parent).or_default().push(entry);
        }
        let mut rows = Vec::new();
        let mut pending = vec![start];
        while let Some(parent) = pending.pop() {
            for entry in by_parent.get(parent).into_iter().flatten() {
                rows.push(FsWalkEntry {
                    node: entry.node.clone(),
                    path: entry
                        .path
                        .strip_prefix(start_path)
                        .filter(|rest| rest.starts_with('/'))
                        .unwrap_or(&entry.path)
                        .to_string(),
                });
                if entry.node.kind == NodeKind::Dir {
                    pending.push(&entry.node.id);
                }
            }
        }
        rows
    }

    fn flat(&self, parent: &str, filter: &FlatFileFilter, sort: FlatSort) -> Option<FlatIndexPage> {
        self.flat_window(parent, filter, sort, 0, 100_000, false, 0)
    }

    #[allow(clippy::too_many_arguments)]
    fn flat_window(
        &self,
        parent: &str,
        filter: &FlatFileFilter,
        sort: FlatSort,
        skip: usize,
        limit: usize,
        force_window: bool,
        window_floor: usize,
    ) -> Option<FlatIndexPage> {
        flat::flat_page(
            &self.index,
            &FlatPageQuery {
                volume_key: ROOT,
                parent_id: parent,
                filter,
                sort,
                skip,
                limit,
                force_window,
                window_floor,
            },
        )
        .expect("flat page")
    }

    fn sqlite_flat(
        &self,
        parent: &str,
        filter: &FlatFileFilter,
        sort: FlatSort,
        skip: usize,
        limit: usize,
    ) -> Option<FlatIndexPage> {
        filedb_flat::flat_page(
            &self.sqlite,
            &FlatPageQuery {
                volume_key: ROOT,
                parent_id: parent,
                filter,
                sort,
                skip,
                limit,
                force_window: false,
                window_floor: 0,
            },
        )
        .expect("sqlite flat page")
    }
}

fn sorts() -> Vec<FlatSort> {
    let keys = [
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
    ];
    std::iter::once(FlatSort::default())
        .chain(keys.into_iter().flat_map(|key| {
            [false, true].map(|desc| FlatSort {
                key: Some(key),
                desc,
            })
        }))
        .collect()
}

fn range(from: Option<&str>, to: Option<&str>) -> Option<FlatTimeRange> {
    Some(FlatTimeRange {
        from: from.map(str::to_string),
        to: to.map(str::to_string),
    })
}

/// List filters that read no path, so every source reads them alike.
fn column_filters() -> Vec<FlatFileFilter> {
    let text = |value: &str| Some(value.to_string());
    vec![
        FlatFileFilter::default(),
        FlatFileFilter {
            name_query: text("REPORT"),
            ..Default::default()
        },
        FlatFileFilter {
            name_query: text("file-1?.*"),
            ..Default::default()
        },
        FlatFileFilter {
            name_query: text("*数据*"),
            ..Default::default()
        },
        FlatFileFilter {
            ext_query: text("T"),
            ..Default::default()
        },
        FlatFileFilter {
            kind_query: text("符号"),
            ..Default::default()
        },
        FlatFileFilter {
            kind_query: text("FILE"),
            ..Default::default()
        },
        FlatFileFilter {
            kind_query: text("unallocated"),
            ..Default::default()
        },
        FlatFileFilter {
            link_query: text("target1"),
            ..Default::default()
        },
        FlatFileFilter {
            inode_query: text("12"),
            ..Default::default()
        },
        FlatFileFilter {
            deleted: Some(true),
            ..Default::default()
        },
        FlatFileFilter {
            deleted: Some(false),
            size_ge: Some(1_000),
            size_le: Some(400_000),
            ..Default::default()
        },
        FlatFileFilter {
            size_mod: Some(FlatSizeMod {
                divisor: 512,
                remainder: 0,
            }),
            ..Default::default()
        },
        FlatFileFilter {
            time_modified: range(Some("2020-01-01 00:00:00"), Some("2023-06-30 23:59:59")),
            ..Default::default()
        },
        FlatFileFilter {
            time_created: range(Some("2021-03-04 05:06:07"), None),
            time_accessed: range(None, Some("2024-12-31 00:00:00")),
            ..Default::default()
        },
        FlatFileFilter {
            extensions: vec!["pdf".into(), "JPG".into()],
            ..Default::default()
        },
        FlatFileFilter {
            other_category_exts: vec!["txt".into(), "pdf".into(), "jpg".into(), "log".into()],
            ..Default::default()
        },
        FlatFileFilter {
            extensions: vec![".gz".into()],
            other_category_exts: vec!["txt".into(), "gz".into()],
            deleted: Some(false),
            ..Default::default()
        },
    ]
}

/// List filters that read the row's path.
fn path_filters() -> Vec<FlatFileFilter> {
    let text = |value: &str| Some(value.to_string());
    vec![
        FlatFileFilter {
            keyword: text("report"),
            ..Default::default()
        },
        FlatFileFilter {
            keyword: text("证据1"),
            ..Default::default()
        },
        FlatFileFilter {
            keyword: text("/a"),
            ..Default::default()
        },
        FlatFileFilter {
            path_query: text("img_"),
            ..Default::default()
        },
        FlatFileFilter {
            path_query: text("/File "),
            ..Default::default()
        },
        FlatFileFilter {
            path_query: text("/report"),
            keyword: text("1"),
            ..Default::default()
        },
        FlatFileFilter {
            keyword: text(":s"),
            ..Default::default()
        },
    ]
}

fn ids(page: &FlatIndexPage) -> Vec<(&str, &str)> {
    page.items
        .iter()
        .map(|entry| (entry.node.id.as_str(), entry.path.as_str()))
        .collect()
}

#[test]
fn flat_listings_follow_the_node_filter_and_order() {
    let volume = volume(random_volume(0xF1A7, 60, 900));
    let mut starts = volume.live_directories();
    starts.truncate(12);
    let filters: Vec<FlatFileFilter> = column_filters()
        .into_iter()
        .chain(path_filters())
        .map(FlatFileFilter::normalized)
        .collect();
    let mut compared = 0;
    for start in &starts {
        let below = volume.below(start);
        for (number, filter) in filters.iter().enumerate() {
            let mut expected: Vec<&FsWalkEntry> = below
                .iter()
                .filter(|entry| flat_filter_keeps(entry, filter))
                .collect();
            // Every order for the first starts, a rotating one for the rest.
            let all = sorts();
            let chosen: Vec<FlatSort> = if start == ROOT || number == 0 {
                all
            } else {
                vec![all[(number + compared) % all.len()]]
            };
            for sort in chosen {
                expected.sort_by(|left, right| sort.compare(left, right));
                let expected_ids: Vec<(&str, &str)> = expected
                    .iter()
                    .map(|entry| (entry.node.id.as_str(), entry.path.as_str()))
                    .collect();
                let page = volume.flat(start, filter, sort).expect("covered");
                assert_eq!(ids(&page), expected_ids, "{start} {sort:?} {filter:?}");
                assert_eq!(page.total, expected_ids.len() as u64);
                compared += 1;

                // A page in the middle, and the window a merge would ask for.
                let (skip, limit) = (expected_ids.len() / 3, 7);
                let middle = volume
                    .flat_window(start, filter, sort, skip, limit, true, skip / 2)
                    .expect("covered");
                assert!(middle.windowed);
                let end = (skip + limit).min(expected_ids.len());
                assert_eq!(ids(&middle), expected_ids[skip / 2..end]);
                assert_eq!(middle.total, expected_ids.len() as u64);
            }
        }

        // Deleted directories that list nothing are reported for splicing.
        let start_path = volume
            .entries
            .iter()
            .find(|entry| entry.node.id == *start)
            .map_or("", |entry| entry.path.as_str());
        let mut gone: Vec<(&str, &str)> = volume
            .entries
            .iter()
            .filter(|entry| {
                entry.node.kind == NodeKind::Dir
                    && entry.node.deleted
                    && entry.path.starts_with(&format!("{start_path}/"))
                    && !volume
                        .entries
                        .iter()
                        .any(|other| other.parent == entry.node.id)
            })
            .map(|entry| (entry.path.as_str(), entry.node.id.as_str()))
            .collect();
        gone.sort_unstable();
        let page = volume
            .flat(start, &FlatFileFilter::default(), FlatSort::default())
            .expect("covered");
        let reported: Vec<(&str, &str)> = page
            .deleted_dirs
            .iter()
            .map(|(id, path)| (id.as_str(), path.as_str()))
            .collect();
        let expected: Vec<(&str, &str)> = gone
            .iter()
            .map(|&(path, id)| (id, &path[start_path.len()..]))
            .collect();
        assert_eq!(reported, expected, "{start}");
        assert_eq!(page.windowed, !expected.is_empty());
    }
    assert!(compared > 600, "{compared} listings compared");

    // What the index cannot answer: a deleted directory, a file, an unknown id.
    let deleted_directory = volume
        .entries
        .iter()
        .find(|entry| entry.node.kind == NodeKind::Dir && entry.node.deleted)
        .expect("a deleted directory");
    let file = volume
        .entries
        .iter()
        .find(|entry| entry.node.kind == NodeKind::File)
        .expect("a file");
    for start in [
        &deleted_directory.node.id,
        &file.node.id,
        &"nope".to_string(),
    ] {
        assert!(volume
            .flat(start, &FlatFileFilter::default(), FlatSort::default())
            .is_none());
        assert!(flat::flat_ext_counts(&volume.index, ROOT, start)
            .expect("counts")
            .is_none());
    }
}

/// Every page of a directory, read `limit` rows at a time.
fn all_pages(
    mut page: impl FnMut(Option<&str>) -> filedb_query::NodePage,
) -> (Vec<FsNode>, Option<usize>) {
    let mut cursor: Option<String> = None;
    let mut items = Vec::new();
    loop {
        let next = page(cursor.as_deref());
        items.extend(next.items);
        cursor = next.next_cursor;
        if cursor.is_none() {
            return (items, next.total);
        }
        assert!(items.len() < 100_000, "the pages never end");
    }
}

fn directory_queries() -> Vec<DirectoryQuery> {
    let mut queries = Vec::new();
    let filters = [
        FlatFileFilter::default(),
        FlatFileFilter {
            name_query: Some("file".into()),
            ..Default::default()
        },
        FlatFileFilter {
            name_query: Some("*1*".into()),
            ..Default::default()
        },
        FlatFileFilter {
            keyword: Some("/re".into()),
            ..Default::default()
        },
        FlatFileFilter {
            path_query: Some("/img_".into()),
            ..Default::default()
        },
        FlatFileFilter {
            extensions: vec!["txt".into()],
            ..Default::default()
        },
        FlatFileFilter {
            other_category_exts: vec!["txt".into(), "pdf".into()],
            ..Default::default()
        },
        FlatFileFilter {
            size_ge: Some(2_000),
            ..Default::default()
        },
        FlatFileFilter {
            deleted: Some(false),
            time_modified: range(Some("2019-01-01 00:00:00"), None),
            ..Default::default()
        },
    ];
    let keys = [
        None,
        Some(FlatSortKey::Kind),
        Some(FlatSortKey::Name),
        Some(FlatSortKey::Ext),
        Some(FlatSortKey::Size),
        Some(FlatSortKey::Created),
        Some(FlatSortKey::Modified),
        Some(FlatSortKey::Link),
        Some(FlatSortKey::Inode),
        Some(FlatSortKey::Path),
        Some(FlatSortKey::Deleted),
    ];
    for (number, filter) in filters.into_iter().enumerate() {
        for (offset, sort) in keys.into_iter().enumerate() {
            // Every key for the plain listing, a few for each filter.
            if number > 0 && (offset + number) % 4 != 0 {
                continue;
            }
            for descending in [false, true] {
                queries.push(DirectoryQuery {
                    filter: filter.clone().normalized(),
                    sort,
                    descending,
                    hide_empty_dirs: (number + offset) % 3 == 0,
                });
            }
        }
    }
    queries
}

#[test]
fn directory_pages_follow_the_memory_page() {
    let volume = volume(random_volume(0xD1A, 70, 800));
    let mut compared = 0;
    for parent in volume.live_directories().into_iter().take(25) {
        let nodes: Vec<FsNode> = volume
            .entries
            .iter()
            .filter(|entry| entry.parent == parent)
            .map(|entry| entry.node.clone())
            .collect();
        for query in directory_queries() {
            let hidden: HashSet<String> = if query.hides_empty_dirs_under(&parent) {
                directory_query::empty_dir_candidates(&nodes)
                    .into_iter()
                    .filter(|id| volume.snapshot.subtree_has_file(id) == Some(false))
                    .collect()
            } else {
                HashSet::new()
            };
            let expected =
                directory_query::memory_page(nodes.clone(), &query, &hidden, None, 100_000)
                    .expect("memory page");
            let (items, total) = all_pages(|cursor| {
                directory::indexed_page(&volume.index, &parent, &query, cursor, 3)
                    .expect("page")
                    .expect("covered")
            });
            assert_eq!(total, expected.total, "{parent} {query:?}");
            assert_eq!(
                serde_json::to_value(&items).expect("items"),
                serde_json::to_value(&expected.items).expect("expected"),
                "{parent} {query:?}"
            );
            compared += 1;
        }
    }
    assert!(compared > 500, "{compared} listings compared");
    assert!(
        directory::indexed_page(&volume.index, "nope", &DirectoryQuery::default(), None, 5)
            .expect("page")
            .is_none()
    );
}

#[test]
fn listings_counts_and_lookups_agree_with_the_sqlite_index() {
    let volume = volume(random_volume(0x10C, 50, 700));
    let connection = filedb_file::open_reader(&volume.sqlite).expect("open sqlite");
    let mut parents = volume.live_directories();
    parents.push("nope".into());
    parents.push(String::new());
    parents.extend(
        volume
            .entries
            .iter()
            .filter(|entry| entry.node.deleted || entry.node.kind != NodeKind::Dir)
            .take(40)
            .map(|entry| entry.node.id.clone()),
    );

    for parent in &parents {
        let expected = all_pages_or_none(|cursor| {
            filedb_query::children_page(&volume.sqlite, parent, cursor, Some(7)).expect("sqlite")
        });
        let actual = all_pages_or_none(|cursor| {
            lookup::children_page(&volume.index, parent, cursor, Some(7)).expect("index")
        });
        assert_eq!(
            serde_json::to_value(&actual).expect("actual"),
            serde_json::to_value(&expected).expect("expected"),
            "children of {parent:?}"
        );
        assert_eq!(
            serde_json::to_value(lookup::children(&volume.index, parent).expect("index"))
                .expect("actual"),
            serde_json::to_value(filedb_query::children(&volume.sqlite, parent).expect("sqlite"))
                .expect("expected"),
            "children of {parent:?}"
        );
        assert_eq!(
            lookup::category_summary(&volume.index, parent).expect("index"),
            filedb_query::category_summary(&volume.sqlite, parent).expect("sqlite"),
            "kinds under {parent:?}"
        );
        assert_eq!(
            lookup::subtree_has_file(&volume.index, parent).expect("index"),
            filedb_subtree::subtree_has_file(&volume.sqlite, parent).expect("sqlite"),
            "files below {parent:?}"
        );
        assert_eq!(
            flat::flat_ext_counts(&volume.index, ROOT, parent).expect("index"),
            filedb_flat::flat_ext_counts(&volume.sqlite, ROOT, parent).expect("sqlite"),
            "extensions below {parent:?}"
        );
    }
    assert_eq!(
        lookup::child_counts(&volume.index, &parents).expect("index"),
        filedb_query::child_counts(&volume.sqlite, &parents).expect("sqlite")
    );
    assert_eq!(
        lookup::subtree_has_files(&volume.index, &parents).expect("index"),
        filedb_subtree::subtree_has_files(&volume.sqlite, &parents).expect("sqlite")
    );

    for entry in &volume.entries {
        let id = &entry.node.id;
        assert_eq!(
            lookup::node_row(&volume.index, id).expect("index"),
            filedb_query::node_row(&connection, id).expect("sqlite"),
            "{id}"
        );
        for path in [entry.path.clone(), entry.path.to_uppercase()] {
            assert_eq!(
                lookup::node_row_by_path(&volume.index, &path).expect("index"),
                filedb_query::node_row_by_path(&connection, &path).expect("sqlite"),
                "{path}"
            );
        }
        let (address, high) = meta_addr::classify(id).columns();
        assert_eq!(
            lookup::node_id_for_meta_addr(&volume.index, address, high, Some(&entry.path))
                .expect("index"),
            filedb_query::node_id_for_meta_addr(&volume.sqlite, address, high, Some(&entry.path))
                .expect("sqlite"),
            "{id}"
        );
    }
    assert_eq!(
        lookup::node_row(&volume.index, "nope").expect("index"),
        None
    );
    assert_eq!(
        lookup::node_row_by_path(&volume.index, "/no/such").expect("index"),
        None
    );
    assert_eq!(
        lookup::node_id_for_meta_addr(&volume.index, 0, 0, None).expect("index"),
        None
    );
    assert_eq!(
        lookup::node_id_for_meta_addr(&volume.index, 987_654_321, 5, None).expect("index"),
        None
    );
}

/// Every page of a listing, or `None` when the index does not cover it.
fn all_pages_or_none(
    mut page: impl FnMut(Option<&str>) -> Option<filedb_query::NodePage>,
) -> Option<(Vec<FsNode>, Option<usize>)> {
    let first = page(None)?;
    let mut items = first.items;
    let mut cursor = first.next_cursor;
    while let Some(after) = cursor {
        let next = page(Some(&after)).expect("a later page of a covered listing");
        items.extend(next.items);
        cursor = next.next_cursor;
        assert!(items.len() < 100_000, "the pages never end");
    }
    Some((items, first.total))
}

fn file_filters(volume: &Volume) -> Vec<FileFilter> {
    let text = |value: &str| Some(value.to_string());
    let some_directory = volume
        .entries
        .iter()
        .find(|entry| entry.node.kind == NodeKind::Dir && !entry.node.deleted)
        .map(|entry| format!("{}/", entry.path))
        .expect("a directory");
    vec![
        FileFilter {
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            name_prefix: text("FILE"),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            name_contains: text("port1"),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            name_glob: text("file-[1-3]?.[tp]*"),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            name_glob: text("*数据*"),
            kinds: vec!["file".into(), "symlink".into()],
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            path_prefix: Some(some_directory),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            path_contains: text("/Report"),
            extensions: vec![".txt".into(), "PDF".into()],
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            extensions: vec![String::new()],
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            kinds: vec!["dir".into(), "unallocated".into(), "socket".into()],
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            min_size: Some(1_000),
            max_size: Some(250_000),
            is_delete: Some(meta_addr::IS_DELETE_LIVE),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            min_size: Some(-5),
            is_delete: Some(meta_addr::IS_DELETE_DELETED),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            max_size: Some(-1),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            is_delete: Some(7),
            limit: 10_000,
            ..Default::default()
        },
        FileFilter {
            limit: 9,
            offset: 40,
            ..Default::default()
        },
        FileFilter {
            limit: 0,
            offset: 3,
            ..Default::default()
        },
    ]
}

#[test]
fn file_queries_and_flat_listings_agree_with_the_sqlite_index() {
    let volume = volume(random_volume(0x5A1, 50, 800));
    for filter in file_filters(&volume) {
        let filter = filter.normalized();
        assert_eq!(
            flat::query_files(&volume.index, &filter).expect("index"),
            filedb_query::query_files(&volume.sqlite, &filter).expect("sqlite"),
            "{filter:?}"
        );
    }

    // The SQLite index tests paths within the volume and the columnar one
    // paths relative to the start; they are the same at the volume's top.
    let everywhere: Vec<FlatFileFilter> = column_filters()
        .into_iter()
        .chain(path_filters())
        .map(FlatFileFilter::normalized)
        .collect();
    let below_a_directory: Vec<FlatFileFilter> = column_filters()
        .into_iter()
        .map(FlatFileFilter::normalized)
        .collect();
    let mut starts = volume.live_directories();
    starts.truncate(6);
    let mut compared = 0;
    for start in &starts {
        let filters = if start == ROOT {
            &everywhere
        } else {
            &below_a_directory
        };
        for (number, filter) in filters.iter().enumerate() {
            let all = sorts();
            for sort in [all[number % all.len()], all[(number * 7 + 3) % all.len()]] {
                for (skip, limit) in [(0, 100_000), (5, 9)] {
                    let expected = volume
                        .sqlite_flat(start, filter, sort, skip, limit)
                        .expect("sqlite covers the start");
                    let actual = volume
                        .flat_window(start, filter, sort, skip, limit, false, 0)
                        .expect("the index covers the start");
                    assert_eq!(
                        ids(&actual),
                        ids(&expected),
                        "{start} {sort:?} {skip}+{limit} {filter:?}"
                    );
                    assert_eq!(
                        serde_json::to_value(&actual.items).expect("actual"),
                        serde_json::to_value(&expected.items).expect("expected")
                    );
                    assert_eq!(
                        (actual.total, &actual.deleted_dirs, actual.windowed),
                        (expected.total, &expected.deleted_dirs, expected.windowed)
                    );
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 150, "{compared} listings compared");
}

#[test]
fn a_start_reads_paths_relative_to_itself() {
    // Under `/Reports`, the keyword `reports` names no file: the SQLite
    // index matched the start's own path here.
    let directory = |parent: &str, id: &str, name: &str, path: &str| SnapshotEntry {
        parent: parent.into(),
        path: path.into(),
        node: FsNode {
            id: id.into(),
            name: name.into(),
            parent_id: Some(parent.into()),
            kind: NodeKind::Dir,
            size: 0,
            deleted: false,
            inode: None,
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        },
    };
    let file = |parent: &str, id: &str, name: &str, path: &str| {
        let mut entry = directory(parent, id, name, path);
        entry.node.kind = NodeKind::File;
        entry
    };
    let volume = volume(vec![
        directory(ROOT, "d1", "Reports", "/Reports"),
        file("d1", "f1", "summary.txt", "/Reports/summary.txt"),
        file("d1", "f2", "reports-2024.txt", "/Reports/reports-2024.txt"),
        directory("d1", "d2", "old reports", "/Reports/old reports"),
        file("d2", "f3", "a.txt", "/Reports/old reports/a.txt"),
    ]);
    let keyword = FlatFileFilter {
        keyword: Some("reports".into()),
        ..Default::default()
    };
    let found = |start: &str| {
        let page = volume
            .flat(start, &keyword, FlatSort::default())
            .expect("covered");
        page.items
            .into_iter()
            .map(|entry| entry.node.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(found("d1"), vec!["f3", "f2"]);
    assert_eq!(found(ROOT), vec!["f3", "f2", "f1"]);
    let counts: BTreeMap<String, u64> = [("txt".to_string(), 3)].into_iter().collect();
    assert_eq!(
        flat::flat_ext_counts(&volume.index, ROOT, "d1").expect("counts"),
        Some(FlatExtCounts {
            counts,
            total: 3,
            deleted_dirs: Vec::new(),
        })
    );
}

/// One volume as the application opens it: an index file of each engine.
struct Readers {
    _directory: tempfile::TempDir,
    sqlite: IndexReader,
    columnar: IndexReader,
}

fn readers(entries: &[SnapshotEntry]) -> Readers {
    let directory = tempfile::tempdir().expect("tempdir");
    let sqlite = super::open(&build_test_index(directory.path(), ROOT, entries)).expect("sqlite");
    let columnar =
        super::open(&build_columnar_index(directory.path(), ROOT, entries)).expect("columnar");
    assert!(matches!(sqlite, IndexReader::Sqlite(_)));
    assert!(matches!(columnar, IndexReader::Columnar(_)));
    Readers {
        _directory: directory,
        sqlite,
        columnar,
    }
}

type RowSeen = (String, String, Option<String>, bool);
type FileSeen = (String, String, u64, String, bool);

/// Every row a reader hands out, sorted: the engines walk in different
/// orders.
fn rows_seen(reader: &IndexReader) -> Vec<RowSeen> {
    let mut seen = Vec::new();
    let flow = super::visit_rows(reader, &mut |row| {
        seen.push((
            row.nid.to_string(),
            row.path.to_string(),
            row.modified.map(str::to_string),
            row.deleted,
        ));
        Ok(ControlFlow::Continue(()))
    })
    .expect("visit rows");
    assert_eq!(flow, ControlFlow::Continue(()));
    seen.sort();
    seen
}

fn files_seen(reader: &IndexReader, scope: Option<&FileScope>) -> Vec<FileSeen> {
    let mut seen = Vec::new();
    let flow = super::visit_files(reader, scope, &mut |file| {
        seen.push((
            file.nid.to_string(),
            file.name.to_string(),
            file.size,
            file.path.to_string(),
            file.deleted,
        ));
        Ok(ControlFlow::Continue(()))
    })
    .expect("visit files");
    assert_eq!(flow, ControlFlow::Continue(()));
    seen.sort();
    seen
}

/// Whether a search reads `entry`: a file that is not a stretch of
/// unallocated space.
fn is_searched(entry: &SnapshotEntry) -> bool {
    entry.node.kind == NodeKind::File
        && !entry.node.id.starts_with("unalloc:")
        && !entry.node.id.starts_with("diskgap:")
}

fn file_seen(entry: &SnapshotEntry) -> FileSeen {
    (
        entry.node.id.clone(),
        entry.node.name.clone(),
        entry.node.size,
        entry.path.clone(),
        entry.node.deleted,
    )
}

#[test]
fn whole_index_reads_agree_with_the_sqlite_index() {
    let entries = random_volume(0x5CA7, 60, 900);
    let readers = readers(&entries);
    let (sqlite, columnar) = (&readers.sqlite, &readers.columnar);

    // What an index says about itself, but for when it was written.
    let identity = |reader: &IndexReader| {
        let mut meta = super::meta(reader).expect("meta");
        meta.indexed_at.clear();
        meta
    };
    assert_eq!(identity(columnar), identity(sqlite));
    assert_eq!(identity(columnar).entry_count, entries.len() as u64);
    assert_eq!(
        super::row_count(columnar).expect("columnar"),
        entries.len() as u64
    );
    assert_eq!(
        super::row_count(sqlite).expect("sqlite"),
        entries.len() as u64
    );

    // Every row, for the timeline.
    let mut expected: Vec<RowSeen> = entries
        .iter()
        .map(|entry| {
            (
                entry.node.id.clone(),
                entry.path.clone(),
                entry.node.timestamps.modified.clone(),
                entry.node.deleted,
            )
        })
        .collect();
    expected.sort();
    assert_eq!(rows_seen(columnar), expected);
    assert_eq!(rows_seen(sqlite), expected);

    // Every file, for a search of the whole volume.
    let mut expected: Vec<FileSeen> = entries
        .iter()
        .filter(|entry| is_searched(entry))
        .map(file_seen)
        .collect();
    expected.sort();
    assert!(expected.len() > 700, "{} files", expected.len());
    assert_eq!(files_seen(columnar, None), expected);
    assert_eq!(files_seen(sqlite, None), expected);

    // A visitor that has seen enough stops either walk.
    for reader in [sqlite, columnar] {
        let mut seen = 0;
        let flow = super::visit_rows(reader, &mut |_| {
            seen += 1;
            Ok(if seen == 5 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            })
        })
        .expect("visit rows");
        assert_eq!((flow, seen), (ControlFlow::Break(()), 5));
        let mut seen = 0;
        let flow = super::visit_files(reader, None, &mut |_| {
            seen += 1;
            Ok(if seen == 3 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            })
        })
        .expect("visit files");
        assert_eq!((flow, seen), (ControlFlow::Break(()), 3));
        let failed = super::visit_files(reader, None, &mut |_| anyhow::bail!("stop here"));
        assert_eq!(failed.expect_err("fails").to_string(), "stop here");
    }

    // Scoped searches: directories (one inside another, a deleted one whose
    // row is listed all the same), single files inside and outside them, and
    // ids that name no file.
    let directories: Vec<&SnapshotEntry> = entries
        .iter()
        .filter(|entry| entry.node.kind == NodeKind::Dir)
        .collect();
    let live: Vec<&SnapshotEntry> = directories
        .iter()
        .copied()
        .filter(|entry| !entry.node.deleted)
        .collect();
    let nested = live
        .iter()
        .copied()
        .find(|entry| entry.parent != ROOT)
        .expect("a nested directory");
    let outer = live
        .iter()
        .copied()
        .find(|entry| entry.node.id == nested.parent)
        .expect("its parent");
    let deleted_with_row = entries
        .iter()
        .find(|entry| entry.node.name == "left behind.txt")
        .map(|entry| entry.parent.clone())
        .expect("a deleted directory that lists a row");
    let files: Vec<&SnapshotEntry> = entries.iter().filter(|entry| is_searched(entry)).collect();
    let stream = entries
        .iter()
        .find(|entry| entry.node.id.starts_with("ntfs-ads:"))
        .expect("a named stream");
    let link = entries
        .iter()
        .find(|entry| entry.node.kind == NodeKind::Symlink)
        .expect("a symlink");
    let scopes = [
        FileScope {
            directories: vec![outer.node.id.clone()],
            files: HashSet::new(),
        },
        FileScope {
            directories: vec![
                nested.node.id.clone(),
                outer.node.id.clone(),
                nested.node.id.clone(),
            ],
            files: [files[0].node.id.clone(), files[7].node.id.clone()].into(),
        },
        FileScope {
            directories: vec![
                deleted_with_row.clone(),
                live[live.len() - 1].node.id.clone(),
                live[live.len() / 2].node.id.clone(),
            ],
            files: [
                stream.node.id.clone(),
                files[files.len() - 1].node.id.clone(),
            ]
            .into(),
        },
        FileScope {
            directories: vec![link.node.id.clone(), "nope".into()],
            files: [link.node.id.clone(), "nope".into()].into(),
        },
        FileScope {
            directories: Vec::new(),
            files: files[..40]
                .iter()
                .map(|entry| entry.node.id.clone())
                .collect(),
        },
        FileScope::default(),
    ];
    let mut scoped = 0;
    for scope in &scopes {
        let roots: Vec<String> = directories
            .iter()
            .filter(|entry| scope.directories.contains(&entry.node.id))
            .map(|entry| format!("{}/", entry.path))
            .collect();
        let mut expected: Vec<FileSeen> = entries
            .iter()
            .filter(|entry| is_searched(entry))
            .filter(|entry| {
                scope.files.contains(&entry.node.id)
                    || roots.iter().any(|root| entry.path.starts_with(root))
            })
            .map(file_seen)
            .collect();
        expected.sort();
        scoped += expected.len();
        assert_eq!(files_seen(columnar, Some(scope)), expected, "{scope:?}");
        assert_eq!(files_seen(sqlite, Some(scope)), expected, "{scope:?}");
    }
    assert!(scoped > 60, "{scoped} files in the scopes");

    // Nodes with the id they are listed under.
    for entry in &entries {
        let expected = Some((
            serde_json::to_value(&entry.node).expect("node"),
            entry.parent.clone(),
        ));
        for reader in [sqlite, columnar] {
            let found = super::node_with_parent(reader, &entry.node.id)
                .expect("lookup")
                .map(|(node, parent)| (serde_json::to_value(node).expect("node"), parent));
            assert_eq!(found, expected, "{}", entry.node.id);
        }
    }
    for reader in [sqlite, columnar] {
        assert!(super::node_with_parent(reader, "nope")
            .expect("lookup")
            .is_none());
    }
}

/// A result that only compares as JSON.
fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).expect("json")
}

/// Every question goes to the engine of the reader it is asked of: one of
/// each kind, with the same answer from both.
#[test]
fn a_reader_of_either_engine_answers_alike() {
    let entries = random_volume(0xD15A, 30, 400);
    let readers = readers(&entries);
    let (sqlite, columnar) = (&readers.sqlite, &readers.columnar);
    let directory = entries
        .iter()
        .find(|entry| entry.node.kind == NodeKind::Dir && !entry.node.deleted)
        .expect("a directory");
    let parents = vec![ROOT.to_string(), directory.node.id.clone(), "nope".into()];

    for parent in &parents {
        assert_eq!(
            json(&super::children(columnar, parent).expect("columnar")),
            json(&super::children(sqlite, parent).expect("sqlite")),
            "children of {parent}"
        );
        assert_eq!(
            json(&super::children_page(columnar, parent, None, Some(5)).expect("columnar")),
            json(&super::children_page(sqlite, parent, None, Some(5)).expect("sqlite")),
            "first page of {parent}"
        );
        assert_eq!(
            super::category_summary(columnar, parent).expect("columnar"),
            super::category_summary(sqlite, parent).expect("sqlite"),
            "kinds under {parent}"
        );
        assert_eq!(
            super::subtree_has_file(columnar, parent).expect("columnar"),
            super::subtree_has_file(sqlite, parent).expect("sqlite"),
            "files below {parent}"
        );
        assert_eq!(
            super::flat_ext_counts(columnar, ROOT, parent).expect("columnar"),
            super::flat_ext_counts(sqlite, ROOT, parent).expect("sqlite"),
            "extensions below {parent}"
        );
        let query = DirectoryQuery {
            sort: Some(FlatSortKey::Size),
            descending: true,
            ..Default::default()
        };
        assert_eq!(
            json(&super::indexed_page(columnar, parent, &query, None, 6).expect("columnar")),
            json(&super::indexed_page(sqlite, parent, &query, None, 6).expect("sqlite")),
            "largest in {parent}"
        );
        let filter = FlatFileFilter::default();
        let page = |reader: &IndexReader| {
            super::flat_page(
                reader,
                &FlatPageQuery {
                    volume_key: ROOT,
                    parent_id: parent,
                    filter: &filter,
                    sort: FlatSort {
                        key: Some(FlatSortKey::Size),
                        desc: true,
                    },
                    skip: 2,
                    limit: 9,
                    force_window: false,
                    window_floor: 0,
                },
            )
            .expect("flat page")
            .map(|page| {
                (
                    serde_json::to_value(page.items).expect("items"),
                    page.total,
                    page.deleted_dirs,
                    page.windowed,
                )
            })
        };
        assert_eq!(page(columnar), page(sqlite), "flat page of {parent}");
    }
    assert_eq!(
        super::child_counts(columnar, &parents).expect("columnar"),
        super::child_counts(sqlite, &parents).expect("sqlite")
    );
    assert_eq!(
        super::subtree_has_files(columnar, &parents).expect("columnar"),
        super::subtree_has_files(sqlite, &parents).expect("sqlite")
    );
    let filter = FileFilter {
        name_contains: Some("report".into()),
        limit: 50,
        ..Default::default()
    };
    assert_eq!(
        super::query_files(columnar, &filter).expect("columnar"),
        super::query_files(sqlite, &filter).expect("sqlite")
    );
    let file = entries
        .iter()
        .find(|entry| entry.node.id.starts_with("ntfs:") && entry.node.kind == NodeKind::File)
        .expect("a file");
    for id in [file.node.id.as_str(), "nope"] {
        assert_eq!(
            super::node_row(columnar, id).expect("columnar"),
            super::node_row(sqlite, id).expect("sqlite")
        );
    }
    for path in [file.path.as_str(), "/no/such"] {
        assert_eq!(
            super::node_row_by_path(columnar, path).expect("columnar"),
            super::node_row_by_path(sqlite, path).expect("sqlite")
        );
    }
    let (address, high) = meta_addr::classify(&file.node.id).columns();
    assert_eq!(
        super::node_id_for_meta_addr(columnar, address, high, None).expect("columnar"),
        Some(file.node.id.clone())
    );
    assert_eq!(
        super::node_id_for_meta_addr(sqlite, address, high, None).expect("sqlite"),
        Some(file.node.id.clone())
    );
}
