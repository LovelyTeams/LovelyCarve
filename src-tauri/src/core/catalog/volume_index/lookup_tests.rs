//! Listings, counts, node lookups, the generic file query and directory
//! pages, on small volumes with known answers.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::test_support::{build_test_index, entries, entry};
use super::{
    category_summary, child_counts, children, children_page, indexed_page, node_id_for_meta_addr,
    node_row, node_row_by_path, open, query_files, subtree_has_file, subtree_has_files,
    ChildCounts, FileFilter, FileHit, IndexReader,
};
use crate::core::catalog::directory_query::{empty_dir_candidates, memory_page, DirectoryQuery};
use crate::core::catalog::flat_query::{FlatFileFilter, FlatSortKey};
use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb, NodeKind};

/// An index of `entries` as the `part:0` volume, with the directory that
/// holds its file.
fn indexed(entries: &[SnapshotEntry]) -> (tempfile::TempDir, IndexReader) {
    let directory = tempfile::tempdir().expect("tempdir");
    let index = open(&build_test_index(directory.path(), "part:0", entries)).expect("open");
    (directory, index)
}

#[test]
fn pages_children_in_natural_order_with_stable_cursor() {
    let (_directory, index) = indexed(&[
        entry("part:0", "file-2", "file-2", NodeKind::File, "/file-2"),
        entry("part:0", "file-10", "file-10", NodeKind::File, "/file-10"),
        entry("part:0", "file-1", "file-1", NodeKind::File, "/file-1"),
        entry("part:0", "dir-b", "b", NodeKind::Dir, "/b"),
    ]);

    let first = children_page(&index, "part:0", None, Some(2))
        .expect("page")
        .expect("covered");
    assert_eq!(first.total, Some(4));
    let names: Vec<&str> = first.items.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, vec!["b", "file-1"]);
    assert!(first.next_cursor.is_some());

    let second = children_page(&index, "part:0", first.next_cursor.as_deref(), Some(10))
        .expect("page")
        .expect("covered");
    let names: Vec<&str> = second.items.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["file-2", "file-10"],
        "natural order: file-2 before file-10"
    );
    assert!(second.next_cursor.is_none());
    assert!(children_page(&index, "part:0", Some("not a cursor"), Some(2)).is_err());
}

#[test]
fn uncovered_directories_fall_back_with_none() {
    let (_directory, index) = indexed(&entries());
    assert!(
        children_page(&index, "ntfs:part:0:not-walked", None, Some(10))
            .expect("page")
            .is_none()
    );
    // A file lists nothing, and an empty id is the root, which this volume
    // is not.
    assert!(children(&index, "file-a").expect("children").is_none());
    assert!(children(&index, "").expect("children").is_none());
    let covered_empty = children(&index, "empty")
        .expect("children")
        .expect("walked empty dir is covered");
    assert!(covered_empty.is_empty());
}

#[test]
fn child_counts_report_listed_and_deleted_rows() {
    let mut deleted = entry("part:0", "gone", "gone", NodeKind::File, "/gone");
    deleted.node.deleted = true;
    let mut all = entries();
    all.push(deleted);
    all.push(entry("part:0", "keep", "keep", NodeKind::File, "/keep"));
    let (_directory, index) = indexed(&all);

    let counts = child_counts(
        &index,
        &[
            "part:0".to_string(),
            "missing".to_string(),
            "empty".to_string(),
        ],
    )
    .expect("counts");
    assert_eq!(
        counts,
        HashMap::from([
            (
                "part:0".to_string(),
                ChildCounts {
                    count: 4,
                    deleted: 1,
                    inexact: false
                }
            ),
            (
                "empty".to_string(),
                ChildCounts {
                    count: 0,
                    deleted: 0,
                    inexact: false
                }
            ),
        ])
    );
}

#[test]
fn query_files_compares_lowercase_and_takes_needles_literally() {
    let (_directory, index) = indexed(&[
        entry(
            "part:0",
            "ntfs:part:0:1",
            "Report.PDF",
            NodeKind::File,
            "/Docs/Report.PDF",
        ),
        entry(
            "part:0",
            "ntfs:part:0:2",
            "notes.txt",
            NodeKind::File,
            "/Docs/notes.txt",
        ),
        entry(
            "part:0",
            "ntfs:part:0:3",
            "100_percent.log",
            NodeKind::File,
            "/100_percent.log",
        ),
        entry(
            "part:0",
            "ntfs:part:0:4",
            "100xpercent.log",
            NodeKind::File,
            "/100xpercent.log",
        ),
    ]);
    let query = |filter: FileFilter| query_files(&index, &filter.normalized()).expect("query");

    let by_ext = query(FileFilter {
        extensions: vec![".PDF".to_string()],
        limit: 10,
        ..FileFilter::default()
    });
    assert_eq!(
        by_ext,
        vec![FileHit {
            nid: "ntfs:part:0:1".into(),
            name: "Report.PDF".into(),
            full_path: "/Docs/Report.PDF".into(),
            kind: "file".into(),
            size: 123,
            is_delete: 2,
        }]
    );

    let by_name = query(FileFilter {
        name_contains: Some("REPORT".to_string()),
        limit: 10,
        ..FileFilter::default()
    });
    assert_eq!(by_name[0].nid, "ntfs:part:0:1");

    let path_prefix = query(FileFilter {
        path_prefix: Some("/DOCS/".to_string()),
        limit: 10,
        ..FileFilter::default()
    });
    assert_eq!(path_prefix.len(), 2);

    let literal_underscore = query(FileFilter {
        name_contains: Some("100_percent".to_string()),
        limit: 10,
        ..FileFilter::default()
    });
    assert_eq!(literal_underscore.len(), 1, "_ is no wildcard");

    let by_size = query(FileFilter {
        min_size: Some(200),
        limit: 10,
        ..FileFilter::default()
    });
    assert!(by_size.is_empty(), "every fixture row is 123 bytes");
}

#[test]
fn meta_addr_and_node_lookups_read_the_index() {
    let (_directory, index) = indexed(&[
        entry("part:0", "ntfs:part:0:512", "mft", NodeKind::File, "/mft"),
        entry(
            "part:0",
            "fat:part:0:/Docs/x.txt",
            "x.txt",
            NodeKind::File,
            "/Docs/x.txt",
        ),
    ]);
    assert_eq!(
        node_id_for_meta_addr(&index, 512, 0, None)
            .expect("lookup")
            .as_deref(),
        Some("ntfs:part:0:512")
    );
    assert_eq!(
        node_id_for_meta_addr(&index, 0, 0, Some("/docs/X.TXT"))
            .expect("lookup")
            .as_deref(),
        Some("fat:part:0:/Docs/x.txt")
    );
    assert!(node_id_for_meta_addr(&index, 999, 0, None)
        .expect("lookup")
        .is_none());
    assert!(node_id_for_meta_addr(&index, 0, 0, None)
        .expect("lookup")
        .is_none());

    let row = node_row(&index, "ntfs:part:0:512")
        .expect("row")
        .expect("present");
    assert_eq!((row.pid.as_str(), row.kind.as_str()), ("part:0", "file"));
    assert_eq!(
        node_row_by_path(&index, "/DOCS/x.txt")
            .expect("row")
            .map(|row| row.nid),
        Some("fat:part:0:/Docs/x.txt".to_string())
    );
    assert!(node_row(&index, "absent").expect("row").is_none());
}

#[test]
fn category_summary_counts_the_listed_kinds() {
    let (_directory, index) = indexed(&entries());
    assert_eq!(
        category_summary(&index, "part:0")
            .expect("summary")
            .expect("covered"),
        vec![("dir".to_string(), 1), ("file".to_string(), 1)]
    );
}

/// Twelve files under `part:0` whose names try a glob: mixed case, digits,
/// characters a pattern language reserves, and characters outside ASCII.
fn glob_fixture() -> (tempfile::TempDir, IndexReader) {
    let entries = [
        ("1", "AUTH.LOG", "/var/log/AUTH.LOG"),
        ("2", "auth.log.1", "/var/log/auth.log.1"),
        ("3", "auth.log.2", "/var/log/auth.log.2"),
        ("4", "auth.log.12", "/var/log/auth.log.12"),
        ("5", "auth.log.3", "/tmp/auth.log.3"),
        ("6", "xauth.log.1", "/var/log/xauth.log.1"),
        ("7", "auth%.log", "/var/log/auth%.log"),
        ("8", "auth_.log", "/var/log/auth_.log"),
        ("9", "日志甲.LOG", "/var/log/日志甲.LOG"),
        ("10", "日志甲乙.log", "/var/log/日志甲乙.log"),
        ("11", "report[1].txt", "/reports/report[1].txt"),
        ("12", "auth' OR 1=1 --.log", "/var/log/auth' OR 1=1 --.log"),
    ]
    .map(|(id, name, path)| {
        entry(
            "part:0",
            &format!("ntfs:part:0:{id}"),
            name,
            NodeKind::File,
            path,
        )
    });
    indexed(&entries)
}

#[test]
fn glob_filters_before_pagination_and_combines_with_directory_scope() {
    let (_directory, index) = glob_fixture();
    let page = |offset| {
        query_files(
            &index,
            &FileFilter {
                name_glob: Some("AUTH*.LOG.[12]".into()),
                path_prefix: Some("/VAR/LOG/".into()),
                kinds: vec!["file".into()],
                limit: 1,
                offset,
                ..FileFilter::default()
            }
            .normalized(),
        )
        .expect("glob page")
    };
    assert_eq!(page(0)[0].name, "auth.log.1");
    assert_eq!(page(1)[0].name, "auth.log.2");
    assert!(page(2).is_empty(), "only two matching files in /var/log");

    let negated = query_files(
        &index,
        &FileFilter {
            name_glob: Some("auth.log.[^1]".into()),
            path_prefix: Some("/var/log/".into()),
            limit: 10,
            ..FileFilter::default()
        }
        .normalized(),
    )
    .expect("negated class");
    assert_eq!(negated.len(), 1);
    assert_eq!(negated[0].name, "auth.log.2");
}

#[test]
fn glob_uses_whole_names_unicode_characters_and_literal_metacharacters() {
    let (_directory, index) = glob_fixture();
    for (pattern, expected) in [
        ("auth", vec![]),
        ("auth%.log", vec!["auth%.log"]),
        ("auth_.log", vec!["auth_.log"]),
        ("日志?.LOG", vec!["日志甲.LOG"]),
        ("report[[]1].txt", vec!["report[1].txt"]),
        ("auth' OR 1=1 --.log", vec!["auth' OR 1=1 --.log"]),
        ("auth.log.[1-2]", vec!["auth.log.1", "auth.log.2"]),
    ] {
        let found = query_files(
            &index,
            &FileFilter {
                name_glob: Some(pattern.into()),
                limit: 50,
                ..FileFilter::default()
            }
            .normalized(),
        )
        .expect("glob query");
        assert_eq!(
            found
                .iter()
                .map(|hit| hit.name.as_str())
                .collect::<Vec<_>>(),
            expected,
            "pattern: {pattern}"
        );
    }
}

#[test]
fn subtree_probe_tells_files_from_empty_directories() {
    let (_directory, index) = indexed(&entries());
    assert_eq!(
        subtree_has_file(&index, "part:0").expect("subtree"),
        Some(true)
    );
    assert_eq!(
        subtree_has_file(&index, "empty").expect("subtree"),
        Some(false)
    );
    assert_eq!(
        subtree_has_files(&index, &["empty".into(), "dir-b".into(), "missing".into()])
            .expect("batch"),
        HashMap::from([("empty".to_string(), false), ("dir-b".to_string(), true)])
    );
}

#[test]
fn deleted_rows_do_not_make_a_subtree_hold_a_file() {
    let mut ghost = entry(
        "ext4:part:0:2",
        "ext4:part:0:90",
        "ghost.txt",
        NodeKind::File,
        "/vendor/ghost.txt",
    );
    ghost.node.deleted = true;
    let (_directory, index) = indexed(&[
        // vendor/ holds two empty directories and a deleted file: nothing a
        // listing shows lies below it.
        entry(
            "part:0",
            "ext4:part:0:2",
            "vendor",
            NodeKind::Dir,
            "/vendor",
        ),
        entry(
            "ext4:part:0:2",
            "ext4:part:0:3",
            "bin",
            NodeKind::Dir,
            "/vendor/bin",
        ),
        entry(
            "ext4:part:0:2",
            "ext4:part:0:4",
            "etc",
            NodeKind::Dir,
            "/vendor/etc",
        ),
        ghost,
        // data/ holds a file, so it and the volume do too.
        entry("part:0", "ext4:part:0:5", "data", NodeKind::Dir, "/data"),
        entry(
            "ext4:part:0:5",
            "ext4:part:0:6",
            "app.db",
            NodeKind::File,
            "/data/app.db",
        ),
    ]);
    let probe = |id: &str| subtree_has_file(&index, id).expect("subtree");
    assert_eq!(probe("ext4:part:0:2"), Some(false));
    assert_eq!(probe("ext4:part:0:3"), Some(false));
    assert_eq!(probe("ext4:part:0:5"), Some(true));
    assert_eq!(probe("part:0"), Some(true));
    // A directory the walk never recorded is unknown, not empty.
    assert_eq!(probe("ext4:part:0:999"), None);
}

/// Every item of the pages of `parent` under `query`, read one row a page.
fn all_pages(
    index: &IndexReader,
    parent: &str,
    query: &DirectoryQuery,
) -> (Vec<FsNode>, Option<usize>) {
    let mut cursor = None;
    let mut items = Vec::new();
    loop {
        let page = indexed_page(index, parent, query, cursor.as_deref(), 1)
            .expect("page")
            .expect("covered");
        items.extend(page.items);
        cursor = page.next_cursor;
        if cursor.is_none() {
            return (items, page.total);
        }
    }
}

#[test]
fn indexed_and_memory_pages_hide_the_same_empty_directories() {
    let mut gone = entry("part:0", "gone", "gone", NodeKind::Dir, "/gone");
    gone.node.deleted = true;
    let mut old = entry(
        "only-deleted",
        "old",
        "old.txt",
        NodeKind::File,
        "/only-deleted/old.txt",
    );
    old.node.deleted = true;
    let entries = vec![
        entry("part:0", "full", "full", NodeKind::Dir, "/full"),
        entry("full", "full-file", "f.txt", NodeKind::File, "/full/f.txt"),
        entry("part:0", "nested", "nested", NodeKind::Dir, "/nested"),
        entry("nested", "inner", "inner", NodeKind::Dir, "/nested/inner"),
        entry("part:0", "deep", "deep", NodeKind::Dir, "/deep"),
        entry("deep", "deep-inner", "inner", NodeKind::Dir, "/deep/inner"),
        entry(
            "deep-inner",
            "deep-file",
            "x.bin",
            NodeKind::File,
            "/deep/inner/x.bin",
        ),
        entry(
            "part:0",
            "only-deleted",
            "only-deleted",
            NodeKind::Dir,
            "/only-deleted",
        ),
        old,
        entry("part:0", "bare", "bare", NodeKind::Dir, "/bare"),
        entry("part:0", "top-file", "a.txt", NodeKind::File, "/a.txt"),
        gone,
    ];
    let (_directory, index) = indexed(&entries);
    let nodes: Vec<FsNode> = entries
        .iter()
        .filter(|entry| entry.parent == "part:0")
        .map(|entry| entry.node.clone())
        .collect();
    // The memory path judges its candidates from the index, as the command
    // layer does: nested empty directories and one that holds only a deleted
    // file are empty; a deleted directory is never judged.
    let hidden: HashSet<String> = subtree_has_files(&index, &empty_dir_candidates(&nodes))
        .expect("subtrees")
        .into_iter()
        .filter_map(|(id, has_file)| (!has_file).then_some(id))
        .collect();
    assert_eq!(
        hidden,
        HashSet::from([
            "bare".to_string(),
            "nested".to_string(),
            "only-deleted".to_string()
        ])
    );
    for (sort, descending) in [(None, false), (Some(FlatSortKey::Size), true)] {
        let query = DirectoryQuery {
            sort,
            descending,
            hide_empty_dirs: true,
            ..Default::default()
        };
        let expected = memory_page(nodes.clone(), &query, &hidden, None, 100).expect("memory");
        let (actual, total) = all_pages(&index, "part:0", &query);
        assert_eq!(total, expected.total);
        assert_eq!(
            serde_json::to_value(&actual).expect("actual"),
            serde_json::to_value(&expected.items).expect("expected"),
            "{query:?}"
        );
        let mut ids: Vec<&str> = actual.iter().map(|node| node.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["deep", "full", "gone", "top-file"]);
    }
    let (all, total) = all_pages(&index, "part:0", &DirectoryQuery::default());
    assert_eq!((all.len(), total), (7, Some(7)));
}

#[test]
fn indexed_and_memory_pages_agree_for_filters_ties_directories_and_sort_directions() {
    let nodes: Vec<_> = [
        ("dir", "folder", NodeKind::Dir, 0),
        ("a", "file-2.txt", NodeKind::File, 2),
        ("b", "file-10.pdf", NodeKind::File, 10),
        ("c", "file-2.txt", NodeKind::File, 2),
    ]
    .into_iter()
    .map(|(id, name, kind, size)| FsNode {
        id: id.into(),
        name: name.into(),
        parent_id: Some("part:0".into()),
        kind,
        size,
        deleted: false,
        inode: None,
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    })
    .collect();
    let entries: Vec<_> = nodes
        .iter()
        .map(|node| SnapshotEntry {
            parent: "part:0".into(),
            path: format!("/{}", node.name),
            node: node.clone(),
        })
        .collect();
    let (_directory, index) = indexed(&entries);
    for filter in [
        FlatFileFilter::default(),
        FlatFileFilter {
            name_query: Some("file-?.txt".into()),
            ..Default::default()
        },
        FlatFileFilter {
            name_query: Some("file* ".into()),
            ..Default::default()
        },
        FlatFileFilter {
            name_query: Some("file".into()),
            ..Default::default()
        },
        FlatFileFilter {
            extensions: vec!["pdf".into()],
            ..Default::default()
        },
        FlatFileFilter {
            size_ge: Some(2),
            ..Default::default()
        },
    ] {
        for sort in [
            None,
            Some(FlatSortKey::Size),
            Some(FlatSortKey::Name),
            Some(FlatSortKey::Deleted),
            Some(FlatSortKey::Inode),
        ] {
            for descending in [false, true] {
                let query = DirectoryQuery {
                    filter: filter.clone(),
                    sort,
                    descending,
                    hide_empty_dirs: false,
                };
                let expected =
                    memory_page(nodes.clone(), &query, &HashSet::new(), None, 100).expect("memory");
                let (actual, total) = all_pages(&index, "part:0", &query);
                assert_eq!(total, expected.total, "{query:?}");
                assert_eq!(
                    serde_json::to_value(actual).expect("actual"),
                    serde_json::to_value(expected.items).expect("expected"),
                    "{query:?}"
                );
            }
        }
    }
}

#[test]
fn a_page_cursor_of_another_directory_is_refused() {
    let (_directory, index) = indexed(&entries());
    let foreign = serde_json::to_string(&entry("x", "elsewhere", "z", NodeKind::File, "/z").node)
        .expect("cursor");
    assert!(indexed_page(
        &index,
        "part:0",
        &DirectoryQuery::default(),
        Some(&foreign),
        10
    )
    .is_err());
    assert!(
        indexed_page(&index, "file-a", &DirectoryQuery::default(), None, 10)
            .expect("page")
            .is_none(),
        "a file is no directory"
    );
}

/// The index file of a volume opens from its path alone.
#[test]
fn an_index_file_opens_by_path() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = build_test_index(directory.path(), "part:0", &entries());
    assert!(Path::new(&path).is_file());
    let index = open(&path).expect("open");
    assert_eq!(super::row_count(&index), 4);
    assert!(open(&directory.path().join("absent.lcx")).is_err());
}
