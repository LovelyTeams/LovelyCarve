//! Whole-index tests: build, read back, compare with a brute-force recount.

mod fixture;
mod query;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use fixture::{build, read_back, sample_tree, shuffled, sorted, TestRow, ROOT};

use crate::builder::IndexBuilder;
use crate::entry::{DirStats, EntryKind};
use crate::natural::natural_cmp;
use crate::reader::{Parent, VolumeIndex};
use crate::IndexError;

/// Rows of `rows` listed under `parent`, as a directory listing orders them.
fn expected_children<'a>(rows: &'a [TestRow], parent: &str) -> Vec<(&'a str, &'a str)> {
    let mut children: Vec<&TestRow> = rows.iter().filter(|row| row.parent == parent).collect();
    children.sort_by(|left, right| {
        natural_cmp(&left.name, &right.name).then_with(|| left.id.cmp(&right.id))
    });
    children
        .into_iter()
        .map(|row| (row.name.as_str(), row.id.as_str()))
        .collect()
}

fn listed(index: &VolumeIndex, parent: Option<u32>) -> Vec<(&str, &str)> {
    index
        .children(parent)
        .map(|row| (index.name(row).expect("name"), index.nid(row).expect("nid")))
        .collect()
}

#[test]
fn every_row_reads_back_exactly_whatever_order_it_arrived_in() {
    let rows = sample_tree(0xA11CE, 300, 4_000);
    let expected = sorted(rows.clone());
    assert_eq!(sorted(read_back(&build(&rows))), expected);
    assert_eq!(sorted(read_back(&build(&shuffled(&rows, 7)))), expected);
}

#[test]
fn children_come_in_name_order_and_subtrees_are_contiguous() {
    let rows = sample_tree(0xBEEF, 200, 3_000);
    let index = build(&rows);
    assert_eq!(listed(&index, None), expected_children(&rows, ROOT));
    let mut below_root = 0;
    for row in index.children(None) {
        assert_eq!(index.parent(row).expect("parent"), Parent::Root);
        below_root += 1 + index.subtree(row).len();
    }
    assert_eq!(below_root, index.rooted_rows().len());

    for row in 0..index.row_count() {
        let nid = index.nid(row).expect("nid");
        if index.kind(row).expect("kind") != EntryKind::Dir {
            assert!(index.subtree(row).is_empty(), "{nid} is a leaf");
            continue;
        }
        if index.row_by_nid(nid).expect("lookup") != Some(row) {
            continue;
        }
        assert_eq!(
            listed(&index, Some(row)),
            expected_children(&rows, nid),
            "{nid}"
        );
        let mut covered = row + 1;
        for child in index.children(Some(row)) {
            assert_eq!(child, covered, "children tile the subtree of {nid}");
            assert_eq!(index.parent(child).expect("parent"), Parent::Row(row));
            covered = index.subtree(child).end;
        }
        assert_eq!(covered, index.subtree(row).end);
    }
}

#[test]
fn lookups_find_rows_by_id_name_and_address() {
    let rows = sample_tree(0x00C0_FFEE, 150, 2_500);
    let index = build(&rows);
    let mut first_with_id: HashMap<&str, &TestRow> = HashMap::new();
    for row in &rows {
        first_with_id.entry(&row.id).or_insert(row);
    }
    for (id, first) in &first_with_id {
        let found = index.row_by_nid(id).expect("lookup").expect("present");
        assert_eq!(index.path(found).expect("path"), first.path, "{id}");
    }
    assert_eq!(index.row_by_nid("ntfs:part:0:0").expect("lookup"), None);

    for row in 0..index.row_count() {
        let name_low = index.name(row).expect("name").to_lowercase();
        let parent = match index.parent(row).expect("parent") {
            Parent::Root => None,
            Parent::Row(above) => Some(above),
            Parent::Orphan => continue,
        };
        let found = index
            .child_by_name(parent, &name_low)
            .expect("lookup")
            .expect("present");
        assert!(found <= row);
        assert_eq!(index.name(found).expect("name").to_lowercase(), name_low);
        assert_eq!(
            index.parent(found).expect("parent"),
            index.parent(row).expect("parent")
        );

        let entry = index.entry(row).expect("entry");
        let by_address = index
            .row_by_meta_addr(entry.meta_addr, entry.meta_addr_high)
            .expect("address");
        assert!(by_address <= row);
        let first = index.entry(by_address).expect("entry");
        assert_eq!(
            (first.meta_addr, first.meta_addr_high),
            (entry.meta_addr, entry.meta_addr_high)
        );
    }
    assert_eq!(
        index.child_by_name(None, "no such name").expect("lookup"),
        None
    );
    assert_eq!(index.row_by_meta_addr(u64::MAX, 7), None);
}

/// Checks that `ranks` orders the rows as `compare` does and gives equal rows
/// equal ranks.
fn assert_ranks(ranks: &[u32], what: &str, compare: impl Fn(u32, u32) -> Ordering) {
    let mut order: Vec<u32> = (0..ranks.len() as u32).collect();
    order.sort_by(|&left, &right| compare(left, right).then(left.cmp(&right)));
    for pair in order.windows(2) {
        let (before, after) = (pair[0], pair[1]);
        let expected = compare(before, after);
        assert_ne!(expected, Ordering::Greater);
        assert_eq!(
            ranks[before as usize].cmp(&ranks[after as usize]),
            expected,
            "{what} of rows {before} and {after}"
        );
    }
}

#[test]
fn ranks_follow_names_ids_and_paths() {
    let rows = sample_tree(0xD00D, 250, 3_500);
    let index = build(&rows);
    let count = index.row_count();
    let names: Vec<&str> = (0..count)
        .map(|row| index.name(row).expect("name"))
        .collect();
    let nids: Vec<&str> = (0..count).map(|row| index.nid(row).expect("nid")).collect();
    let paths: Vec<String> = (0..count)
        .map(|row| index.path(row).expect("path"))
        .collect();
    let columns = index.order_columns();
    assert_ranks(columns.name_rank, "name rank", |left, right| {
        natural_cmp(names[left as usize], names[right as usize])
    });
    assert_ranks(columns.nid_rank, "id rank", |left, right| {
        nids[left as usize].cmp(nids[right as usize])
    });
    assert_ranks(columns.path_rank, "path rank", |left, right| {
        paths[left as usize]
            .as_bytes()
            .cmp(paths[right as usize].as_bytes())
    });

    let mut by_name: Vec<u32> = (0..count).collect();
    by_name.sort_by(|&left, &right| {
        natural_cmp(names[left as usize], names[right as usize])
            .then_with(|| nids[left as usize].cmp(nids[right as usize]))
    });
    let key = |row: u32| (names[row as usize], nids[row as usize]);
    assert_eq!(
        columns
            .by_name
            .iter()
            .map(|&row| key(row))
            .collect::<Vec<_>>(),
        by_name.iter().map(|&row| key(row)).collect::<Vec<_>>()
    );
    let addresses: Vec<(u64, u64)> = (0..count)
        .map(|row| {
            let entry = index.entry(row).expect("entry");
            (entry.meta_addr, entry.meta_addr_high)
        })
        .collect();
    assert!(columns.by_meta.windows(2).all(
        |pair| (addresses[pair[0] as usize], pair[0]) < (addresses[pair[1] as usize], pair[1])
    ));
}

/// Recounts one directory from the input rows. The walk did not list the
/// directories in `unlisted`.
fn recount(
    rows: &[TestRow],
    unlisted: &HashSet<&str>,
    id: &str,
    live: bool,
    memo: &mut HashMap<String, DirStats>,
) -> DirStats {
    if let Some(known) = memo.get(id) {
        return *known;
    }
    let mut stats = DirStats {
        complete: live && !unlisted.contains(id),
        ..DirStats::default()
    };
    for row in rows.iter().filter(|row| row.parent == id) {
        stats.children += 1;
        if row.deleted {
            stats.deleted_children += 1;
        } else if row.kind == EntryKind::Dir {
            let below = recount(rows, unlisted, &row.id, true, memo);
            stats.live_files_below += below.live_files_below;
            stats.complete &= below.complete;
        } else {
            stats.live_files_below += 1;
        }
    }
    memo.insert(id.to_string(), stats);
    stats
}

#[test]
fn directory_statistics_match_a_recount() {
    let rows = sample_tree(0x00FA_CADE, 220, 3_000);
    let index = build(&rows);
    let unlisted = HashSet::new();
    let mut memo = HashMap::new();
    assert_eq!(
        index.summary().root,
        recount(&rows, &unlisted, ROOT, true, &mut memo)
    );
    assert_eq!(index.summary().entry_count, rows.len() as u64);
    let directories = rows.iter().filter(|row| row.kind == EntryKind::Dir).count();
    assert_eq!(index.summary().dir_count, directories as u64);
    let mut checked = 0;
    for row in 0..index.row_count() {
        let Some(stats) = index.dir_stats(row) else {
            assert_ne!(index.kind(row).expect("kind"), EntryKind::Dir);
            continue;
        };
        let live = index.is_walked(row).expect("walked");
        let nid = index.nid(row).expect("nid");
        let expected = recount(&rows, &unlisted, nid, live, &mut memo);
        assert_eq!(stats, expected, "{}", index.path(row).expect("path"));
        assert_eq!(index.children(Some(row)).count() as u32, stats.children);
        checked += 1;
    }
    assert_eq!(checked, directories);
}

#[test]
fn directories_the_walk_did_not_list_are_told_from_empty_ones() {
    let rows = sample_tree(0x0DD_BA11, 180, 2_000);
    let live: Vec<&TestRow> = rows
        .iter()
        .filter(|row| row.kind == EntryKind::Dir && !row.deleted)
        .collect();
    // Every seventh live directory was not reached, every eleventh was not
    // readable, and the reader lost one whose own record is gone.
    let unreached: HashSet<&str> = live.iter().step_by(7).map(|row| &*row.id).collect();
    let mut unreadable: Vec<(String, String, String)> = live
        .iter()
        .step_by(11)
        .map(|row| {
            (
                row.path.clone(),
                row.id.clone(),
                format!("open {}", row.name),
            )
        })
        .collect();
    unreadable.push((
        "/ghost".into(),
        "ntfs:part:0:9".into(),
        "bad signature".into(),
    ));
    let unlisted: HashSet<&str> = unreached
        .iter()
        .copied()
        .chain(unreadable.iter().map(|(_, id, _)| id.as_str()))
        .collect();

    let mut builder = IndexBuilder::new(fixture::identity());
    for id in &unreached {
        builder.unlisted(id);
    }
    for row in &rows {
        builder
            .push(&row.parent, &row.fields(), &row.path)
            .expect("push");
    }
    for (path, id, error) in &unreadable {
        builder.unreadable(id, path, error);
        // Reported twice, kept once.
        builder.unreadable(id, path, error);
    }
    let index = builder
        .finish(false, &|| false)
        .expect("finish")
        .into_index()
        .expect("open");
    index.verify().expect("verify");

    assert!(index.summary().root_walked);
    assert_eq!(sorted(read_back(&index)), sorted(rows.clone()));
    let mut memo = HashMap::new();
    assert_eq!(
        index.summary().root,
        recount(&rows, &unlisted, ROOT, true, &mut memo)
    );
    for row in 0..index.row_count() {
        let nid = index.nid(row).expect("nid");
        let live_directory = index.kind(row).expect("kind") == EntryKind::Dir
            && !index.is_deleted(row).expect("deleted");
        assert_eq!(
            index.is_walked(row).expect("walked"),
            live_directory && !unlisted.contains(nid),
            "{nid}"
        );
        if let Some(stats) = index.dir_stats(row) {
            let expected = recount(&rows, &unlisted, nid, live_directory, &mut memo);
            assert_eq!(stats, expected, "{nid}");
        }
    }

    unreadable.sort();
    let stored: Vec<(String, String, String)> = index
        .unreadable()
        .expect("unreadable")
        .into_iter()
        .map(|found| (found.path.into(), found.id.into(), found.error.into()))
        .collect();
    assert_eq!(stored, unreadable);
}

#[test]
fn an_unreadable_top_level_is_not_an_empty_volume() {
    let mut builder = IndexBuilder::new(fixture::identity());
    builder.unreadable(ROOT, "", "no root directory");
    let index = builder
        .finish(false, &|| false)
        .expect("finish")
        .into_index()
        .expect("open");
    index.verify().expect("verify");
    assert_eq!(index.row_count(), 0);
    assert!(!index.summary().root_walked);
    assert!(!index.summary().root.complete);
    assert_eq!(
        index.unreadable().expect("unreadable"),
        vec![crate::Unreadable {
            id: ROOT,
            path: "",
            error: "no root directory",
        }]
    );

    let empty = build(&[]);
    assert!(empty.summary().root_walked && empty.summary().root.complete);
    assert_eq!(empty.unreadable().expect("unreadable"), vec![]);
}

#[test]
fn extensions_are_numbered_in_byte_order_and_counted() {
    let rows = sample_tree(0x5EED5, 120, 2_000);
    let index = build(&rows);
    let mut expected: HashMap<String, u32> = HashMap::new();
    for row in rows.iter().filter(|row| row.kind == EntryKind::File) {
        let extension = crate::extension_of(&row.name).map(str::to_lowercase);
        *expected.entry(extension.unwrap_or_default()).or_default() += 1;
    }
    let counts = index.extension_counts().expect("counts");
    assert_eq!(counts.first().map(|first| first.0), Some(""));
    assert!(counts[1..].windows(2).all(|pair| pair[0].0 < pair[1].0));
    for &(extension, count) in &counts {
        assert_eq!(
            count,
            expected.get(extension).copied().unwrap_or_default(),
            "{extension:?}"
        );
    }
    assert_eq!(
        counts.iter().map(|&(_, count)| count).sum::<u32>(),
        expected.values().sum::<u32>()
    );
    for row in 0..index.row_count() {
        let name = index.name(row).expect("name");
        let expected = (index.kind(row).expect("kind") != EntryKind::Dir)
            .then(|| crate::extension_of(name).map(str::to_lowercase))
            .flatten();
        assert_eq!(
            index.extension(row).expect("extension").map(str::to_string),
            expected,
            "{name:?}"
        );
    }
}

#[test]
fn rows_under_unknown_parents_and_odd_paths_survive() {
    let mut rows = vec![
        TestRow::dir(ROOT, "d1", "Docs", "/Docs"),
        TestRow::file("d1", "f1", "a.txt", "/Docs/a.txt"),
        // A named stream: listed beside its file, path ends in `file:stream`.
        TestRow {
            parent_id: Some("f1".into()),
            meta_addr_high: 99,
            ..TestRow::file("d1", "s1", "a.txt:secret (数据流)", "/Docs/a.txt:secret")
        },
        // A path that does not continue its directory's path.
        TestRow::file("d1", "f2", "moved.bin", "/elsewhere/moved.bin"),
        // Listed under an id that is no directory of this index.
        TestRow::dir("ghost", "d2", "lost", "/gone/lost"),
        TestRow::file("ghost", "f3", "note", "/gone/note"),
        TestRow::file("d2", "f4", "inner.log", "/gone/lost/inner.log"),
        // A directory whose own path differs from what its children imply.
        TestRow::dir(ROOT, "d3", "alias", "/alias"),
        TestRow::file("d3", "f5", "x", "/real/x"),
        TestRow::file("d3", "f6", "y", "/real/y"),
    ];
    let expected = sorted(rows.clone());
    let index = build(&rows);
    assert_eq!(sorted(read_back(&index)), expected);
    let groups = index.orphan_groups().expect("groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].0, "ghost");
    let top: Vec<&str> = index
        .orphan_children(groups[0].1.clone())
        .map(|row| index.name(row).expect("name"))
        .collect();
    assert_eq!(top, vec!["lost", "note"]);
    let lost = index.row_by_nid("d2").expect("lookup").expect("present");
    assert_eq!(index.parent(lost).expect("parent"), Parent::Orphan);
    assert_eq!(listed(&index, Some(lost)), vec![("inner.log", "f4")]);

    // The same rows with the directory arriving after its children.
    rows.reverse();
    assert_eq!(sorted(read_back(&build(&rows))), expected);
}

#[test]
fn repeated_ids_resolve_to_the_first_row_the_walk_produced() {
    let rows = vec![
        TestRow::dir(ROOT, "d1", "a", "/a"),
        TestRow::dir(ROOT, "d2", "b", "/b"),
        TestRow::file("d1", "f1", "one", "/a/one"),
        // A second name of the same file.
        TestRow::file("d2", "f1", "uno", "/b/uno"),
        // The directory `a` listed a second time, under `b`.
        TestRow::dir("d2", "d1", "again", "/b/again"),
    ];
    let index = build(&rows);
    assert_eq!(sorted(read_back(&index)), sorted(rows.clone()));
    let first = index.row_by_nid("f1").expect("lookup").expect("present");
    assert_eq!(index.path(first).expect("path"), "/a/one");
    let directory = index.row_by_nid("d1").expect("lookup").expect("present");
    assert_eq!(index.path(directory).expect("path"), "/a");
    assert_eq!(listed(&index, Some(directory)), vec![("one", "f1")]);
    let again = index
        .child_by_name(index.row_by_nid("d2").expect("lookup"), "again")
        .expect("lookup")
        .expect("present");
    assert!(
        index.subtree(again).is_empty(),
        "the repeated row is a leaf"
    );
    assert_eq!(index.dir_stats(again), index.dir_stats(directory));
    // `b` holds `uno` and the repeated directory. That directory's own rows
    // sit earlier in the tree, so what it adds is unknown from here: `b`
    // counts the one file it is sure of and reports itself incomplete.
    let b = index.row_by_nid("d2").expect("lookup").expect("present");
    assert_eq!(
        index.dir_stats(b),
        Some(DirStats {
            children: 2,
            deleted_children: 0,
            live_files_below: 1,
            complete: false,
        })
    );
}

#[test]
fn parent_cycles_lose_no_rows() {
    let rows = vec![
        TestRow::file(ROOT, "f0", "ok", "/ok"),
        // Two directories naming each other as parent, and one naming itself.
        TestRow::dir("c2", "c1", "one", "/two/one"),
        TestRow::dir("c1", "c2", "two", "/one/two"),
        TestRow::file("c2", "f1", "leaf", "/one/two/leaf"),
        TestRow::dir("me", "me", "self", "/self/self"),
    ];
    let index = build(&rows);
    assert_eq!(sorted(read_back(&index)), sorted(rows));
    assert_eq!(index.rooted_rows().len(), 1);
    assert_eq!(index.orphan_groups().expect("groups").len(), 2);
}

#[test]
fn path_order_handles_names_that_extend_a_directory_name() {
    let rows = vec![
        TestRow::dir(ROOT, "d1", "a", "/a"),
        TestRow::file("d1", "f1", "x", "/a/x"),
        TestRow::file(ROOT, "f2", "a.txt", "/a.txt"),
        TestRow::file(ROOT, "f3", "a b", "/a b"),
        TestRow::file(ROOT, "f4", "ab", "/ab"),
        TestRow::file(ROOT, "f5", "a", "/a"),
        // A second directory with the same name: both share the prefix `/a/`.
        TestRow::dir(ROOT, "d2", "a", "/a"),
        TestRow::file("d2", "f6", "0", "/a/0"),
        TestRow::file("d2", "f7", "z", "/a/z"),
    ];
    let index = build(&rows);
    let mut by_rank: Vec<(u32, String)> = (0..index.row_count())
        .map(|row| {
            (
                index.order_columns().path_rank[row as usize],
                index.path(row).expect("path"),
            )
        })
        .collect();
    by_rank.sort();
    let ranked: Vec<(u32, &str)> = by_rank
        .iter()
        .map(|(rank, path)| (*rank, path.as_str()))
        .collect();
    assert_eq!(
        ranked,
        vec![
            (0, "/a"),
            (0, "/a"),
            (0, "/a"),
            (1, "/a b"),
            (2, "/a.txt"),
            (3, "/a/0"),
            (4, "/a/x"),
            (5, "/a/z"),
            (6, "/ab"),
        ]
    );
}

#[test]
fn files_round_trip_and_damage_is_detected() {
    let rows = sample_tree(0xF11E, 80, 1_200);
    let mut builder = IndexBuilder::new(fixture::identity());
    for row in &rows {
        builder
            .push(&row.parent, &row.fields(), &row.path)
            .expect("push");
    }
    let built = builder.finish(true, &|| false).expect("finish");
    assert!(built.stats().total() > std::time::Duration::ZERO);
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory
        .path()
        .join(format!("index-test.{}", crate::FILE_EXTENSION));
    let written = built.write_to(&path).expect("write");
    assert_eq!(written, std::fs::metadata(&path).expect("stat").len());
    assert!(
        matches!(built.write_to(&path), Err(IndexError::Io(_))),
        "an existing file is never overwritten"
    );
    let bytes = std::fs::read(&path).expect("read");
    assert_eq!(bytes, built.to_bytes().expect("bytes"));
    {
        let index = VolumeIndex::open(&path).expect("open");
        index.verify().expect("verify");
        assert_eq!(index.byte_len(), written);
        assert_eq!(index.identity(), &fixture::identity());
        assert!(index.summary().truncated);
        assert_eq!(sorted(read_back(&index)), sorted(rows));
    }

    let damaged = |name: &str, bytes: &[u8]| {
        let path = directory.path().join(name);
        std::fs::write(&path, bytes).expect("write damaged copy");
        VolumeIndex::open(&path)
    };
    assert!(matches!(
        damaged("short", &bytes[..bytes.len() - 1]),
        Err(IndexError::Corrupt(_))
    ));
    assert!(matches!(
        damaged("tiny", &bytes[..40]),
        Err(IndexError::Unsupported(_))
    ));
    assert!(matches!(
        damaged(
            "text",
            b"just some text that is long enough to hold a header, but is not one"
        ),
        Err(IndexError::Unsupported(_))
    ));
    let mut flipped = bytes.clone();
    flipped[17] ^= 0x40;
    assert!(matches!(
        damaged("header", &flipped),
        Err(IndexError::Corrupt(_))
    ));
    let mut flipped = bytes.clone();
    let last = flipped.len() - 5;
    flipped[last] ^= 0x01;
    assert!(
        matches!(damaged("table", &flipped), Err(IndexError::Corrupt(_))),
        "the section table has its own checksum"
    );
    // A flipped byte inside any section is caught by the full check; opening
    // reads no section data, so it only fails when the byte sits in the one
    // section opening decodes.
    let header = crate::format::Header::decode(&bytes).expect("header");
    let table = &bytes[header.table_offset as usize..];
    let sections: Vec<crate::format::TableEntry> = table
        .as_chunks::<{ crate::format::TABLE_ENTRY_LEN }>()
        .0
        .iter()
        .filter_map(|entry| crate::format::TableEntry::decode(entry))
        .collect();
    assert_eq!(sections.len(), header.section_count as usize);
    for section in &sections {
        let at = (section.offset + section.len / 2) as usize;
        let mut flipped = bytes.clone();
        flipped[at] ^= 0x10;
        match damaged(&format!("section-{}", section.id), &flipped) {
            Ok(index) => assert!(index.verify().is_err(), "section {}", section.id),
            Err(error) => assert!(
                matches!(error, IndexError::Corrupt(_)),
                "section {}: {error}",
                section.id
            ),
        }
    }
}

#[test]
fn the_file_does_not_depend_on_the_order_rows_arrived_in() {
    // Rows sharing a node id are told apart by which came first, so they are
    // the one thing the input order decides; leave the later ones out.
    let mut seen = std::collections::HashSet::new();
    let rows: Vec<TestRow> = sample_tree(0x5EED, 150, 2_500)
        .into_iter()
        .filter(|row| seen.insert(row.id.clone()))
        .collect();
    let bytes_of = |rows: &[TestRow]| {
        let mut builder = IndexBuilder::new(fixture::identity());
        for row in rows {
            builder
                .push(&row.parent, &row.fields(), &row.path)
                .expect("push");
        }
        builder
            .finish(false, &|| false)
            .expect("finish")
            .to_bytes()
            .expect("bytes")
    };
    let expected = bytes_of(&rows);
    for seed in [3, 11] {
        let index = VolumeIndex::from_bytes(&bytes_of(&shuffled(&rows, seed))).expect("open");
        let original = VolumeIndex::from_bytes(&expected).expect("open");
        assert_eq!(index.sections(), original.sections(), "seed {seed}");
    }
}

#[test]
fn the_section_table_says_what_the_file_holds() {
    let index = build(&sample_tree(0x5EC7, 40, 400));
    let sections = index.sections();
    let named = |name: &str| {
        sections
            .iter()
            .find(|section| section.name == name)
            .unwrap_or_else(|| panic!("no section {name}"))
    };
    let rows = u64::from(index.row_count());
    assert_eq!(
        (named("Parent").element, named("Parent").bytes),
        (4, rows * 4)
    );
    assert_eq!(
        (named("Flags").element, named("Flags").bytes),
        (2, rows * 2)
    );
    assert_eq!(named("NameOffsets").bytes, (rows + 1) * 4);
    assert_eq!(named("TimeModified").bytes, rows * 8);
    for section in &sections {
        assert!(!section.name.is_empty(), "section {}", section.id);
        assert!(section.offset + section.bytes <= index.byte_len());
    }
}

#[test]
fn every_row_with_a_name_is_found_however_many_share_it() {
    // The deleted leftovers of one temporary file, written again and again,
    // beside names that differ in case only.
    let mut rows = vec![TestRow::dir(ROOT, "d", "tmp", "/tmp")];
    for number in 0..3_000 {
        let mut row = TestRow::file(
            "d",
            &format!("f{number:04}"),
            "~Cache.TMP",
            "/tmp/~Cache.TMP",
        );
        row.deleted = number != 0;
        rows.push(row);
    }
    rows.push(TestRow::file("d", "g1", "~cache.tmp", "/tmp/~cache.tmp"));
    rows.push(TestRow::file("d", "g2", "~cache.tmp0", "/tmp/~cache.tmp0"));
    rows.push(TestRow::file(ROOT, "g3", "~CACHE.tmp", "/~CACHE.tmp"));
    let index = build(&shuffled(&rows, 5));

    let directory = index.row_by_nid("d").expect("lookup").expect("present");
    let found = index
        .children_by_name(Some(directory), "~cache.tmp")
        .expect("lookup");
    assert_eq!(found.len(), 3_001);
    assert!(found.windows(2).all(|pair| pair[0] < pair[1]), "row order");
    for &row in found {
        assert_eq!(index.parent(row).expect("parent"), Parent::Row(directory));
        assert_eq!(index.name(row).expect("name").to_lowercase(), "~cache.tmp");
    }
    assert_eq!(
        index
            .child_by_name(Some(directory), "~cache.tmp")
            .expect("lookup"),
        found.first().copied()
    );
    let top = index.children_by_name(None, "~cache.tmp").expect("lookup");
    assert_eq!(top.len(), 1);
    assert_eq!(index.nid(top[0]).expect("nid"), "g3");
    let none: &[u32] = &[];
    for missing in ["~cache", "~cache.tm", "~cache.tmp1", ""] {
        assert_eq!(
            index
                .children_by_name(Some(directory), missing)
                .expect("lookup"),
            none,
            "{missing:?}"
        );
    }
    // A file has no children, and neither has a row outside the index.
    assert_eq!(
        index
            .children_by_name(Some(top[0]), "~cache.tmp")
            .expect("lookup"),
        none
    );
    assert_eq!(
        index
            .children_by_name(Some(u32::MAX - 7), "~cache.tmp")
            .expect("lookup"),
        none
    );
}

/// `bytes` with the first and last element of the section `name` exchanged
/// (`repeat` writes the first over the last instead), and every checksum put
/// right again: a file only the full check can tell from a sound one.
fn with_disturbed_order(bytes: &[u8], name: &str, repeat: bool) -> Vec<u8> {
    use crate::format::{Header, SectionId, TableEntry, TABLE_ENTRY_LEN};

    let header = Header::decode(bytes).expect("header");
    let table_start = header.table_offset as usize;
    let mut table: Vec<TableEntry> = bytes[table_start..]
        .as_chunks::<TABLE_ENTRY_LEN>()
        .0
        .iter()
        .filter_map(|entry| TableEntry::decode(entry))
        .collect();
    let target = *table
        .iter()
        .find(|entry| SectionId::name_of(entry.id).as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no section {name}"));
    let (start, end) = (
        target.offset as usize,
        (target.offset + target.len) as usize,
    );
    let mut disturbed = bytes.to_vec();
    let first: [u8; 4] = bytes[start..start + 4].try_into().expect("element");
    let last: [u8; 4] = bytes[end - 4..end].try_into().expect("element");
    assert_ne!(first, last, "{name} holds different rows");
    disturbed[end - 4..end].copy_from_slice(&first);
    if !repeat {
        disturbed[start..start + 4].copy_from_slice(&last);
    }
    let checksum = crc32fast::hash(&disturbed[start..end]);
    for entry in &mut table {
        // A section stored once for two ids changes for both.
        if (entry.offset, entry.len) == (target.offset, target.len) {
            entry.crc = checksum;
        }
    }
    let table_bytes: Vec<u8> = table.iter().flat_map(TableEntry::encode).collect();
    disturbed[table_start..].copy_from_slice(&table_bytes);
    let header = Header {
        table_crc: crc32fast::hash(&table_bytes),
        ..header
    };
    disturbed[..crate::format::HEADER_LEN].copy_from_slice(&header.encode());
    disturbed
}

#[test]
fn an_order_out_of_order_fails_the_full_check() {
    let rows = sample_tree(0x0DD, 30, 300);
    let mut builder = IndexBuilder::new(fixture::identity());
    for row in &rows {
        builder
            .push(&row.parent, &row.fields(), &row.path)
            .expect("push");
    }
    let bytes = builder
        .finish(false, &|| false)
        .expect("finish")
        .to_bytes()
        .expect("bytes");
    VolumeIndex::from_bytes(&bytes)
        .expect("open")
        .verify()
        .expect("the file is sound before it is disturbed");

    for name in ["ByName", "ByMeta", "ByNid", "ByChild"] {
        for repeat in [false, true] {
            let disturbed = with_disturbed_order(&bytes, name, repeat);
            let index = VolumeIndex::from_bytes(&disturbed).expect("the checksums are right");
            assert!(
                matches!(index.verify(), Err(IndexError::Corrupt(_))),
                "{name}, repeat {repeat}"
            );
        }
    }
}

#[test]
fn empty_and_cancelled_builds() {
    let index = build(&[]);
    assert_eq!(index.row_count(), 0);
    assert_eq!(index.children(None).count(), 0);
    assert_eq!(index.row_by_nid("anything").expect("lookup"), None);
    assert_eq!(index.child_by_name(None, "anything").expect("lookup"), None);
    assert_eq!(index.row_by_meta_addr(0, 0), None);
    assert!(index.entry(0).is_err());
    assert_eq!(index.extension_counts().expect("counts"), vec![("", 0)]);
    assert_eq!(
        index.summary().root,
        DirStats {
            complete: true,
            ..DirStats::default()
        }
    );

    let mut builder = IndexBuilder::new(fixture::identity());
    assert!(builder.is_empty());
    let row = TestRow::file(ROOT, "f", "a", "/a");
    builder.push(ROOT, &row.fields(), &row.path).expect("push");
    assert_eq!(builder.len(), 1);
    assert!(matches!(
        builder.finish(false, &|| true),
        Err(IndexError::Cancelled)
    ));
}
