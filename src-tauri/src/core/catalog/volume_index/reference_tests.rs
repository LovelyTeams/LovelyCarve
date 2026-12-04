//! The index-backed queries against their definitions.
//!
//! One random volume is queried through its index and answered a second time
//! from the walked rows themselves: with the node-level definitions the live
//! paths use (`flat_filter_keeps`, `FlatSort::compare`,
//! `directory_query::memory_page`), or with a plain scan of the rows written
//! out here. The rows define the result.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;

use super::test_support::source;
use super::{
    category_summary, child_counts, children, children_page, finish_index, flat_ext_counts,
    flat_page, identity_of, indexed_page, meta, node_id_for_meta_addr, node_row, node_row_by_path,
    node_with_parent, parent_key, push_entry, query_files, row_count, subtree_has_file,
    subtree_has_files, verify, visit_files, visit_rows, ChildCounts, FileFilter, FileHit,
    FileScope, FlatExtCounts, FlatIndexPage, FlatPageQuery, IndexReader, NodePage, NodeRow,
};
use crate::core::catalog::directory_query::{self, DirectoryQuery};
use crate::core::catalog::flat_query::{
    flat_ext_of, flat_filter_keeps, kind_name, FlatFileFilter, FlatSizeMod, FlatSort, FlatSortKey,
    FlatTimeRange,
};
use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
use crate::core::common::natsort::natural_cmp;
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

/// One volume behind its index and as the rows it was built from.
struct Volume {
    index: IndexReader,
    entries: Vec<SnapshotEntry>,
    /// The live directories the walk did not list in full.
    unlisted: HashSet<String>,
}

fn volume(entries: Vec<SnapshotEntry>) -> Volume {
    walked_in_part(entries, HashSet::new())
}

/// A volume whose walk did not list the directories in `unlisted`.
fn walked_in_part(entries: Vec<SnapshotEntry>, unlisted: HashSet<String>) -> Volume {
    let mut builder = volume_index::IndexBuilder::new(identity_of(&source(ROOT), 1024));
    for entry in &entries {
        push_entry(&mut builder, entry).expect("push");
    }
    for id in &unlisted {
        builder.unlisted(id);
    }
    let index = finish_index(builder, false, None)
        .expect("lay out")
        .into_index()
        .expect("open");
    verify(&index).expect("verify");
    Volume {
        index: IndexReader::new(index),
        entries,
        unlisted,
    }
}

/// [`random_volume`], every sixth live directory of it not listed.
fn random_volume_walked_in_part(seed: u64, directory_count: usize, file_count: usize) -> Volume {
    let entries = random_volume(seed, directory_count, file_count);
    let unlisted = entries
        .iter()
        .filter(|entry| entry.node.kind == NodeKind::Dir && !entry.node.deleted)
        .step_by(6)
        .map(|entry| entry.node.id.clone())
        .collect();
    walked_in_part(entries, unlisted)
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

    /// Whether the walk listed `id`: the volume, or a live directory.
    fn is_walked(&self, id: &str) -> bool {
        !self.unlisted.contains(id)
            && (id == ROOT
                || self.entries.iter().any(|entry| {
                    entry.node.id == id && entry.node.kind == NodeKind::Dir && !entry.node.deleted
                }))
    }

    /// The rows listed under `parent`, in walk order.
    fn listed_under(&self, parent: &str) -> Vec<&SnapshotEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.parent == parent)
            .collect()
    }

    /// The path of `start` within the volume; empty for the volume itself.
    fn path_of(&self, start: &str) -> &str {
        self.entries
            .iter()
            .find(|entry| entry.node.id == start)
            .map_or("", |entry| entry.path.as_str())
    }

    /// The rows below `start` (the volume key, or a directory id) with their
    /// paths relative to it: what a flat listing of `start` ranges over.
    fn below(&self, start: &str) -> Vec<FsWalkEntry> {
        let start_path = self.path_of(start);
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

    /// Whether a live row that is no directory lies below `start`, reached
    /// through live directories only. Without one it is unknown when a
    /// directory on the way was not listed.
    fn has_file_below(&self, start: &str) -> Option<bool> {
        let mut known = true;
        let mut pending = vec![start];
        while let Some(parent) = pending.pop() {
            known &= !self.unlisted.contains(parent);
            for entry in self.listed_under(parent) {
                if entry.node.deleted {
                    continue;
                }
                if entry.node.kind != NodeKind::Dir {
                    return Some(true);
                }
                pending.push(&entry.node.id);
            }
        }
        known.then_some(false)
    }

    /// The deleted directories below `start` that list nothing, as
    /// `(node id, path relative to start)` in path order.
    fn childless_deleted_dirs(&self, start: &str) -> Vec<(String, String)> {
        let start_path = self.path_of(start);
        let mut gone: Vec<(&str, &str)> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.node.kind == NodeKind::Dir
                    && entry.node.deleted
                    && entry.path.starts_with(&format!("{start_path}/"))
                    && self.listed_under(&entry.node.id).is_empty()
            })
            .map(|entry| (entry.path.as_str(), entry.node.id.as_str()))
            .collect();
        gone.sort_unstable();
        gone.into_iter()
            .map(|(path, id)| (id.to_string(), path[start_path.len()..].to_string()))
            .collect()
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
        flat_page(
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

/// List filters that read no path.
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
                // The rows come back as the nodes the walk produced.
                let expected_nodes: Vec<&FsNode> =
                    expected.iter().map(|entry| &entry.node).collect();
                let listed_nodes: Vec<&FsNode> =
                    page.items.iter().map(|entry| &entry.node).collect();
                assert_eq!(
                    serde_json::to_value(&listed_nodes).expect("listed"),
                    serde_json::to_value(&expected_nodes).expect("expected")
                );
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
                let page = volume
                    .flat_window(start, filter, sort, 5, 9, false, 0)
                    .expect("covered");
                if !page.windowed {
                    let end = 14.min(expected_ids.len());
                    assert_eq!(ids(&page), expected_ids[5.min(end)..end]);
                }
            }
        }

        // Deleted directories that list nothing are reported for splicing.
        let expected = volume.childless_deleted_dirs(start);
        let page = volume
            .flat(start, &FlatFileFilter::default(), FlatSort::default())
            .expect("covered");
        assert_eq!(page.deleted_dirs, expected, "{start}");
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
        assert!(flat_ext_counts(&volume.index, ROOT, start)
            .expect("counts")
            .is_none());
    }
}

/// Every page of a listing, or `None` when the index does not cover it.
fn all_pages(
    mut page: impl FnMut(Option<&str>) -> Option<NodePage>,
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
    let mut compared = 0;
    compared += check_directory_pages(&volume(random_volume(0xD1A, 70, 800)));
    compared += check_directory_pages(&random_volume_walked_in_part(0xD1B, 70, 300));
    assert!(compared > 800, "{compared} listings compared");
}

/// Compares directory pages of `volume`; returns how many.
fn check_directory_pages(volume: &Volume) -> usize {
    let mut compared = 0;
    let walked = volume
        .live_directories()
        .into_iter()
        .filter(|id| volume.is_walked(id));
    for parent in walked.take(25) {
        let nodes: Vec<FsNode> = volume
            .listed_under(&parent)
            .into_iter()
            .map(|entry| entry.node.clone())
            .collect();
        for query in directory_queries() {
            let hidden: HashSet<String> = if query.hides_empty_dirs_under(&parent) {
                directory_query::empty_dir_candidates(&nodes)
                    .into_iter()
                    .filter(|id| volume.has_file_below(id) == Some(false))
                    .collect()
            } else {
                HashSet::new()
            };
            let expected =
                directory_query::memory_page(nodes.clone(), &query, &hidden, None, 100_000)
                    .expect("memory page");
            let (items, total) = all_pages(|cursor| {
                indexed_page(&volume.index, &parent, &query, cursor, 3).expect("page")
            })
            .expect("covered");
            assert_eq!(total, expected.total, "{parent} {query:?}");
            assert_eq!(
                serde_json::to_value(&items).expect("items"),
                serde_json::to_value(&expected.items).expect("expected"),
                "{parent} {query:?}"
            );
            compared += 1;
        }
    }
    for uncovered in volume
        .unlisted
        .iter()
        .map(String::as_str)
        .chain(std::iter::once("nope"))
    {
        assert!(
            indexed_page(
                &volume.index,
                uncovered,
                &DirectoryQuery::default(),
                None,
                5
            )
            .expect("page")
            .is_none(),
            "{uncovered}"
        );
    }
    compared
}

/// Where a row stands in its tree, read off the walked row.
fn node_row_of(entry: &SnapshotEntry) -> NodeRow {
    NodeRow {
        nid: entry.node.id.clone(),
        pid: entry.parent.clone(),
        name: entry.node.name.clone(),
        kind: kind_name(entry.node.kind).to_string(),
        full_path: entry.path.clone(),
    }
}

#[test]
fn listings_counts_and_lookups_follow_the_walked_rows() {
    check_listings(&volume(random_volume(0x10C, 50, 700)));
    check_listings(&random_volume_walked_in_part(0x10D, 70, 250));
}

fn check_listings(volume: &Volume) {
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

    let mut expected_counts = HashMap::new();
    let mut expected_subtrees = HashMap::new();
    for parent in &parents {
        // A listing is in natural name order, then by node id.
        let mut listed = volume.listed_under(parent_key(parent));
        listed.sort_by(|left, right| {
            natural_cmp(&left.node.name, &right.node.name)
                .then_with(|| left.node.id.cmp(&right.node.id))
        });
        let walked = volume.is_walked(parent);
        let expected_nodes = walked.then(|| {
            serde_json::to_value(listed.iter().map(|entry| &entry.node).collect::<Vec<_>>())
                .expect("expected")
        });
        assert_eq!(
            children(&volume.index, parent)
                .expect("children")
                .map(|nodes| serde_json::to_value(nodes).expect("children")),
            expected_nodes,
            "children of {parent:?}"
        );
        let paged = all_pages(|cursor| {
            children_page(&volume.index, parent, cursor, Some(7)).expect("page")
        });
        assert_eq!(
            paged
                .as_ref()
                .map(|(nodes, _)| serde_json::to_value(nodes).expect("pages")),
            expected_nodes,
            "pages of {parent:?}"
        );
        assert_eq!(
            paged.map(|(_, total)| total),
            walked.then_some(Some(listed.len())),
            "total of {parent:?}"
        );

        // Kinds are counted for whatever is listed under an id, walked or not.
        let mut kinds: BTreeMap<&str, u64> = BTreeMap::new();
        for entry in &listed {
            *kinds.entry(kind_name(entry.node.kind)).or_default() += 1;
        }
        assert_eq!(
            category_summary(&volume.index, parent).expect("summary"),
            Some(
                kinds
                    .into_iter()
                    .map(|(kind, count)| (kind.to_string(), count))
                    .collect()
            ),
            "kinds under {parent:?}"
        );

        let has_file = walked.then(|| volume.has_file_below(parent)).flatten();
        assert_eq!(
            subtree_has_file(&volume.index, parent).expect("subtree"),
            has_file,
            "files below {parent:?}"
        );
        if walked {
            expected_counts.insert(
                parent.clone(),
                ChildCounts {
                    count: listed.len() as u64,
                    deleted: listed.iter().filter(|entry| entry.node.deleted).count() as u64,
                    inexact: false,
                },
            );
            if let Some(has_file) = has_file {
                expected_subtrees.insert(parent.clone(), has_file);
            }
        }

        // A flat start is a walked id, or the image root for the volume.
        let start = if parent_key(parent) == "root" {
            ROOT
        } else {
            parent.as_str()
        };
        let expected_extensions = volume.is_walked(start).then(|| {
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            for row in volume.below(start) {
                if row.node.kind == NodeKind::File {
                    *counts.entry(flat_ext_of(&row.node)).or_default() += 1;
                }
            }
            FlatExtCounts {
                total: counts.values().sum(),
                counts,
                deleted_dirs: volume.childless_deleted_dirs(start),
            }
        });
        assert_eq!(
            flat_ext_counts(&volume.index, ROOT, parent).expect("extensions"),
            expected_extensions,
            "extensions below {parent:?}"
        );
    }
    assert_eq!(
        child_counts(&volume.index, &parents).expect("counts"),
        expected_counts
    );
    assert_eq!(
        subtree_has_files(&volume.index, &parents).expect("subtrees"),
        expected_subtrees
    );

    for entry in &volume.entries {
        let id = &entry.node.id;
        assert_eq!(
            node_row(&volume.index, id).expect("row"),
            Some(node_row_of(entry)),
            "{id}"
        );
        for path in [entry.path.clone(), entry.path.to_uppercase()] {
            assert_eq!(
                node_row_by_path(&volume.index, &path).expect("row"),
                Some(node_row_of(entry)),
                "{path}"
            );
        }
        let (address, high) = meta_addr::classify(id).columns();
        assert_eq!(
            node_id_for_meta_addr(&volume.index, address, high, Some(&entry.path))
                .expect("address"),
            Some(id.clone()),
            "{id}"
        );
        let found = node_with_parent(&volume.index, id)
            .expect("lookup")
            .map(|(node, parent)| (serde_json::to_value(node).expect("node"), parent));
        assert_eq!(
            found,
            Some((
                serde_json::to_value(&entry.node).expect("node"),
                entry.parent.clone()
            )),
            "{id}"
        );
    }
    assert_eq!(node_row(&volume.index, "nope").expect("row"), None);
    assert_eq!(
        node_row_by_path(&volume.index, "/no/such").expect("row"),
        None
    );
    assert_eq!(
        node_id_for_meta_addr(&volume.index, 0, 0, None).expect("address"),
        None
    );
    assert_eq!(
        node_id_for_meta_addr(&volume.index, 987_654_321, 5, None).expect("address"),
        None
    );
    assert!(node_with_parent(&volume.index, "nope")
        .expect("lookup")
        .is_none());
}

/// Whether `pattern` matches all of `text`: `*` any run, `?` one character,
/// `[...]` one character of a set, with `a-z` ranges and a leading `^` to
/// negate. Written out here so that the index is not judged by its own
/// matcher.
fn glob_matches(pattern: &[char], text: &[char]) -> bool {
    let Some((&first, rest)) = pattern.split_first() else {
        return text.is_empty();
    };
    match first {
        '*' => (0..=text.len()).any(|skipped| glob_matches(rest, &text[skipped..])),
        '?' => !text.is_empty() && glob_matches(rest, &text[1..]),
        '[' => {
            let Some((&character, text_rest)) = text.split_first() else {
                return false;
            };
            let negated = rest.first() == Some(&'^');
            let set_start = usize::from(negated);
            // A `]` right after the opening is a member of the set.
            let Some(close) = rest[set_start..]
                .iter()
                .skip(1)
                .position(|&member| member == ']')
                .map(|at| at + set_start + 1)
            else {
                return false;
            };
            let set = &rest[set_start..close];
            let mut member = 0;
            let mut found = false;
            while member < set.len() {
                if member + 2 < set.len() && set[member + 1] == '-' {
                    found |= (set[member]..=set[member + 2]).contains(&character);
                    member += 3;
                } else {
                    found |= set[member] == character;
                    member += 1;
                }
            }
            found != negated && glob_matches(&rest[close + 1..], text_rest)
        }
        literal => text.first() == Some(&literal) && glob_matches(rest, &text[1..]),
    }
}

/// The generic file query answered from the walked rows.
fn file_hits(entries: &[SnapshotEntry], filter: &FileFilter) -> Vec<FileHit> {
    let wanted_extensions: Vec<&String> = filter
        .extensions
        .iter()
        .filter(|extension| !extension.is_empty())
        .collect();
    let keeps = |entry: &&SnapshotEntry| {
        let node = &entry.node;
        let name = node.name.to_lowercase();
        let path = entry.path.to_lowercase();
        let extension = flat_ext_of(node);
        filter
            .name_prefix
            .as_deref()
            .is_none_or(|prefix| name.starts_with(prefix))
            && filter
                .name_contains
                .as_deref()
                .is_none_or(|needle| name.contains(needle))
            && filter.name_glob.as_deref().is_none_or(|pattern| {
                glob_matches(
                    &pattern.chars().collect::<Vec<_>>(),
                    &name.chars().collect::<Vec<_>>(),
                )
            })
            && filter
                .path_prefix
                .as_deref()
                .is_none_or(|prefix| path.starts_with(prefix))
            && filter
                .path_contains
                .as_deref()
                .is_none_or(|needle| path.contains(needle))
            // A row without an extension is in no list of extensions.
            && (filter.extensions.is_empty()
                || (!extension.is_empty() && wanted_extensions.contains(&&extension)))
            && (filter.kinds.is_empty()
                || filter.kinds.iter().any(|kind| kind == kind_name(node.kind)))
            && filter
                .min_size
                .is_none_or(|bound| i128::from(node.size) >= i128::from(bound))
            && filter
                .max_size
                .is_none_or(|bound| i128::from(node.size) <= i128::from(bound))
            && match filter.is_delete {
                None => true,
                Some(meta_addr::IS_DELETE_DELETED) => node.deleted,
                Some(meta_addr::IS_DELETE_LIVE) => !node.deleted,
                Some(_) => false,
            }
    };
    let mut kept: Vec<&SnapshotEntry> = entries.iter().filter(keeps).collect();
    kept.sort_by(|left, right| {
        natural_cmp(&left.node.name, &right.node.name)
            .then_with(|| left.node.id.cmp(&right.node.id))
    });
    kept.into_iter()
        .skip(filter.offset)
        .take(filter.limit.clamp(1, 5_000))
        .map(|entry| FileHit {
            nid: entry.node.id.clone(),
            name: entry.node.name.clone(),
            full_path: entry.path.clone(),
            kind: kind_name(entry.node.kind).to_string(),
            size: entry.node.size as i64,
            is_delete: meta_addr::is_delete_value(entry.node.deleted),
        })
        .collect()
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
            name_glob: text("*[^0-9][0-9].t?t"),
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
fn file_queries_follow_the_walked_rows() {
    let volume = volume(random_volume(0x5A1, 50, 800));
    let mut matched = 0;
    for filter in file_filters(&volume) {
        let filter = filter.normalized();
        let expected = file_hits(&volume.entries, &filter);
        matched += expected.len();
        assert_eq!(
            query_files(&volume.index, &filter).expect("query"),
            expected,
            "{filter:?}"
        );
    }
    assert!(matched > 1_500, "{matched} rows matched");
}

#[test]
fn a_start_reads_paths_relative_to_itself() {
    // Under `/Reports`, the keyword `reports` names no file by the path of
    // the start itself.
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
        // A sibling whose name starts like `Reports`: not below it.
        directory(ROOT, "d3", "Reports2", "/Reports2"),
        file("d3", "f4", "b.txt", "/Reports2/b.txt"),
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
    assert_eq!(found(ROOT), vec!["f3", "f4", "f2", "f1"]);
    let counts: BTreeMap<String, u64> = [("txt".to_string(), 3)].into_iter().collect();
    assert_eq!(
        flat_ext_counts(&volume.index, ROOT, "d1").expect("counts"),
        Some(FlatExtCounts {
            counts,
            total: 3,
            deleted_dirs: Vec::new(),
        })
    );
}

type RowSeen = (String, String, Option<String>, bool);
type FileSeen = (String, String, u64, String, bool);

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

/// The files a search of `scope` reads, sorted.
fn files_seen(index: &IndexReader, scope: Option<&FileScope>) -> Vec<FileSeen> {
    let mut seen = Vec::new();
    let flow = visit_files(index, scope, &mut |file| {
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

#[test]
fn whole_index_reads_follow_the_walked_rows() {
    let entries = random_volume(0x5CA7, 60, 900);
    let volume = volume(entries.clone());
    let index = &volume.index;

    let said = meta(index);
    assert_eq!(
        (
            said.image_id.as_str(),
            said.volume_key.as_str(),
            said.entry_count
        ),
        ("img", ROOT, entries.len() as u64)
    );
    assert_eq!(row_count(index), entries.len() as u64);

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
    let mut seen: Vec<RowSeen> = Vec::new();
    let flow = visit_rows(index, &mut |row| {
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
    assert_eq!(seen, expected);

    // Every file, for a search of the whole volume.
    let mut expected: Vec<FileSeen> = entries
        .iter()
        .filter(|entry| is_searched(entry))
        .map(file_seen)
        .collect();
    expected.sort();
    assert!(expected.len() > 700, "{} files", expected.len());
    assert_eq!(files_seen(index, None), expected);

    // A visitor that has seen enough stops the walk, and its error ends it.
    let mut seen = 0;
    let flow = visit_rows(index, &mut |_| {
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
    let flow = visit_files(index, None, &mut |_| {
        seen += 1;
        Ok(if seen == 3 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        })
    })
    .expect("visit files");
    assert_eq!((flow, seen), (ControlFlow::Break(()), 3));
    let failed = visit_files(index, None, &mut |_| anyhow::bail!("stop here"));
    assert_eq!(failed.expect_err("fails").to_string(), "stop here");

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
        // The names of a directory are unique here, so the rows below one are
        // the rows whose path continues its own.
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
        assert_eq!(files_seen(index, Some(scope)), expected, "{scope:?}");
    }
    assert!(scoped > 60, "{scoped} files in the scopes");
}

#[test]
fn directories_differing_in_case_keep_their_own_files() {
    let dir = |id: &str, name: &str| SnapshotEntry {
        parent: ROOT.into(),
        path: format!("/{name}"),
        node: FsNode {
            id: id.into(),
            name: name.into(),
            parent_id: Some(ROOT.into()),
            kind: NodeKind::Dir,
            size: 0,
            deleted: false,
            inode: None,
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        },
    };
    let file = |parent: &str, parent_name: &str, id: &str, name: &str| {
        let mut entry = dir(id, name);
        entry.parent = parent.into();
        entry.path = format!("/{parent_name}/{name}");
        entry.node.parent_id = Some(parent.into());
        entry.node.kind = NodeKind::File;
        entry
    };
    // A case-sensitive volume: `Data` and `data` are two directories.
    let volume = volume(vec![
        dir("upper", "Data"),
        file("upper", "Data", "u1", "one.txt"),
        dir("lower", "data"),
        file("lower", "data", "l1", "two.txt"),
        file("lower", "data", "l2", "three.txt"),
    ]);
    let below = |start: &str| {
        volume
            .flat(start, &FlatFileFilter::default(), FlatSort::default())
            .expect("covered")
            .items
            .into_iter()
            .map(|entry| entry.node.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(below("upper"), vec!["u1"]);
    assert_eq!(below("lower"), vec!["l2", "l1"]);
    let scope = FileScope {
        directories: vec!["upper".into()],
        files: HashSet::new(),
    };
    assert_eq!(
        files_seen(&volume.index, Some(&scope))
            .into_iter()
            .map(|file| file.0)
            .collect::<Vec<_>>(),
        vec!["u1"]
    );
}
