//! Nodes into an index and back.

use tokio_util::sync::CancellationToken;
use volume_index::IndexBuilder;

use super::test_support::{entry, source};
use super::*;
use crate::core::filesystem::tree::fs_tree::NodeKind;

/// A volume with the row shapes that need more than plain columns: a
/// deleted directory, a symlink, a named stream, timestamps in several
/// spellings and names differing only in case.
fn varied_entries() -> Vec<SnapshotEntry> {
    let mut docs = entry("part:0", "ntfs:part:0:40", "Docs", NodeKind::Dir, "/Docs");
    docs.node.parent_id = Some("part:0".into());
    docs.node.size = 0;
    docs.node.timestamps = Mactb {
        modified: Some("2024-02-29T23:59:59.123456700+00:00".into()),
        accessed: Some("2024-03-01T00:00:00+00:00".into()),
        created: Some("2019-07-01T08:30:00.500+00:00".into()),
        mft_changed: Some("2024-02-29T23:59:59.123456+00:00".into()),
        birth: Some("2019-07-01T08:30:00.500+00:00".into()),
    };

    let mut report = entry(
        "ntfs:part:0:40",
        "ntfs:part:0:41",
        "Report 10.PDF",
        NodeKind::File,
        "/Docs/Report 10.PDF",
    );
    report.node.parent_id = Some("ntfs:part:0:40".into());
    report.node.size = 5_000_000_000;
    report.node.inode = Some(41);
    report.node.has_snapshot = true;
    report.node.timestamps.modified = Some("2024-05-06T07:08:09Z".into());
    report.node.timestamps.accessed = Some("2024-05-06T07:08:09.120".into());
    report.node.timestamps.created = Some("not a time".into());
    report.node.timestamps.birth = Some(String::new());

    let mut stream = entry(
        "ntfs:part:0:40",
        "ntfs-ads:part:0:41:736563726574",
        "Report 10.PDF:secret (数据流)",
        NodeKind::File,
        "/Docs/Report 10.PDF:secret",
    );
    stream.node.parent_id = Some("ntfs:part:0:41".into());
    stream.node.inode = Some(41);

    let mut lower = entry(
        "ntfs:part:0:40",
        "ntfs:part:0:42",
        "report 2.pdf",
        NodeKind::File,
        "/Docs/report 2.pdf",
    );
    lower.node.deleted = true;
    lower.node.inode = None;

    let mut link = entry(
        "part:0",
        "ntfs:part:0:43",
        "链接",
        NodeKind::Symlink,
        "/链接",
    );
    link.node.link_target = Some("/Docs/Report 10.PDF".into());

    let mut gone = entry("part:0", "ntfs:part:0:44", "gone", NodeKind::Dir, "/gone");
    gone.node.deleted = true;

    let gap = entry(
        "part:0",
        "unalloc:part:0:0x1000:0x2000",
        "未分配空间",
        NodeKind::Unallocated,
        "/未分配空间",
    );
    vec![docs, report, stream, lower, link, gone, gap]
}

/// `(parent, path, node as JSON)` of every row, in one fixed order.
fn rows_of(index: &VolumeIndex) -> Vec<(String, String, serde_json::Value)> {
    let mut rows: Vec<_> = (0..index.row_count())
        .map(|row| {
            let node = node_of(index.entry(row).expect("entry"));
            (
                index.query_parent_id(row).expect("parent").to_string(),
                index.path(row).expect("path"),
                serde_json::to_value(node).expect("node json"),
            )
        })
        .collect();
    rows.sort_by(|left, right| (&left.1, left.2.to_string()).cmp(&(&right.1, right.2.to_string())));
    rows
}

fn rows_of_entries(entries: &[SnapshotEntry]) -> Vec<(String, String, serde_json::Value)> {
    let mut rows: Vec<_> = entries
        .iter()
        .map(|entry| {
            (
                entry.parent.clone(),
                entry.path.clone(),
                serde_json::to_value(&entry.node).expect("node json"),
            )
        })
        .collect();
    rows.sort_by(|left, right| (&left.1, left.2.to_string()).cmp(&(&right.1, right.2.to_string())));
    rows
}

#[test]
fn nodes_and_paths_round_trip_through_an_index() {
    let entries = varied_entries();
    let index = index_entries(entries.iter().cloned(), &source("part:0"), 1 << 30)
        .expect("lay out")
        .into_index()
        .expect("open");
    verify(&index).expect("verify");
    assert_eq!(rows_of(&index), rows_of_entries(&entries));

    // A named stream is addressed by its record and the hash of its name, a
    // span of unallocated space by its bounds.
    let stream = index
        .row_by_nid("ntfs-ads:part:0:41:736563726574")
        .expect("lookup")
        .expect("present");
    let stored = index.entry(stream).expect("entry");
    assert_eq!(stored.meta_addr, 41);
    assert_eq!(stored.meta_addr_high, meta_addr::fnv1a64(b"secret"));
    assert_eq!(
        index.row_by_meta_addr(41, 0),
        index.row_by_nid("ntfs:part:0:41").expect("lookup")
    );
    let gap = index
        .row_by_nid("unalloc:part:0:0x1000:0x2000")
        .expect("lookup")
        .expect("present");
    let stored = index.entry(gap).expect("entry");
    assert_eq!((stored.meta_addr, stored.meta_addr_high), (0x1000, 0x2000));
}

#[test]
fn an_index_says_which_walk_it_holds() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("index.lcx");
    let mut walk = source("part:0");
    walk.truncated = true;
    let built = index_entries(varied_entries(), &walk, 4096).expect("lay out");
    write_verified(&built, &output).expect("write");
    let index = open(&output).expect("open");
    let said = meta(&index);
    assert_eq!(
        IndexMeta {
            indexed_at: String::new(),
            ..said.clone()
        },
        IndexMeta {
            image_id: "img".into(),
            volume_key: "part:0".into(),
            vol_id: 0,
            built_at: "2026-07-27T00:00:00Z".into(),
            fingerprint: "sha256:fp".into(),
            entry_count: 7,
            truncated: true,
            indexed_at: String::new(),
        }
    );
    assert!(!said.indexed_at.is_empty());
    assert_eq!(index.identity().source_volume_size, 4096);
    assert_eq!(row_count(&index), 7);
}

#[test]
fn a_cancelled_layout_gives_no_index() {
    let mut builder = IndexBuilder::new(identity_of(&source("part:0"), 1024));
    for entry in varied_entries() {
        push_entry(&mut builder, &entry).expect("push");
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = finish_index(builder, false, Some(&cancel))
        .err()
        .expect("cancelled");
    assert_eq!(
        crate::core::common::error::code_of(&error),
        Some(crate::core::common::error::ErrorCode::Cancelled)
    );
}

#[test]
fn every_row_is_handed_out_in_full() {
    use std::ops::ControlFlow;

    let entries = varied_entries();
    let index = index_entries(entries.iter().cloned(), &source("part:0"), 1 << 30)
        .expect("lay out")
        .into_index()
        .expect("open");
    let mut seen: Vec<(String, String, serde_json::Value)> = Vec::new();
    let mut rows: Vec<u32> = Vec::new();
    let flow = visit_nodes(&index, &mut |row| {
        rows.push(row.row);
        seen.push((
            row.parent.to_string(),
            row.path.to_string(),
            serde_json::to_value(&row.node).expect("node json"),
        ));
        Ok(ControlFlow::Continue(()))
    })
    .expect("visit");
    assert_eq!(flow, ControlFlow::Continue(()));
    // Row order, every row once.
    assert_eq!(rows, (0..index.row_count()).collect::<Vec<_>>());
    seen.sort_by(|left, right| (&left.1, left.2.to_string()).cmp(&(&right.1, right.2.to_string())));
    assert_eq!(seen, rows_of_entries(&entries));

    // The visitor can stop the walk.
    let mut first = 0;
    let flow = visit_nodes(&index, &mut |_| {
        first += 1;
        Ok(ControlFlow::Break(()))
    })
    .expect("visit");
    assert_eq!((flow, first), (ControlFlow::Break(()), 1));
}
