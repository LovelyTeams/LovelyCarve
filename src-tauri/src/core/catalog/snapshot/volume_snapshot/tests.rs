//! Walk regressions: what a walk refuses, and the tree an NTFS scan becomes.

use super::test_support::{walk, walked_listings, WalkedListings};
use super::*;

fn node(id: &str, name: &str, kind: NodeKind) -> FsNode {
    FsNode {
        id: id.to_string(),
        name: name.to_string(),
        parent_id: None,
        kind,
        size: 0,
        deleted: false,
        inode: None,
        timestamps: Mactb::default(),
        link_target: None,
        has_snapshot: false,
    }
}

#[test]
fn a_logical_volume_is_indexed_with_its_partition() {
    use crate::core::common::error::{code_of, ErrorCode};
    use crate::core::evidence::partitions::lvm2::test_support::fragmented;
    const EXT: &[u8] = include_bytes!("../../../../../vendor/ext4-view/test_data/audit_ext.bin");
    let directory = tempfile::tempdir().expect("tempdir");
    let source = directory.path().join("lvm.raw");
    std::fs::write(&source, fragmented(EXT)).expect("write image");
    let image = Arc::new(EvidenceSession::open(&source).expect("open image"));

    // Walking the LVM partition descends into the logical volume: its files
    // are among the partition's rows, below the volume's own node.
    let (listings, _) = walk(&image, "part:0", 1000).expect("partition walk");
    let volumes = listings.children("part:0").expect("partition root");
    assert!(
        volumes
            .iter()
            .any(|node| node.id == "lvm:0:0" && node.kind == NodeKind::Dir),
        "{volumes:?}"
    );
    let inline = listings
        .children("lvm:0:0")
        .expect("logical volume root")
        .into_iter()
        .find(|node| node.name == "inline")
        .expect("a file of the logical volume");
    assert_eq!(inline.id, "ext4:lvm:0:0:12");

    // A walk of the logical volume alone would hold the same files again.
    let refused = walk(&image, "lvm:0:0", 1000).expect_err("logical volume refused");
    assert_eq!(code_of(&refused), Some(ErrorCode::InvalidInput));
    assert!(refused.to_string().contains("part:0"), "{refused:#}");
}

fn edge(
    record: u64,
    parent: u64,
    name: &str,
    kind: NodeKind,
    deleted: bool,
    parent_id: &str,
) -> NtfsTreeEdge {
    let mut node = node(&format!("ntfs:part:0:{record}"), name, kind);
    node.parent_id = Some(parent_id.to_string());
    node.deleted = deleted;
    node.inode = Some(record);
    NtfsTreeEdge {
        record_number: record,
        parent_record_number: parent,
        node,
    }
}

/// The rows [`emit_tree`] hands over for a `part:0` volume rooted at record
/// 5, and what the walk reported.
fn emitted_tree(
    edges: Vec<NtfsTreeEdge>,
    ads: Vec<NtfsAdsStream>,
) -> (WalkedListings, WalkOutcome) {
    let mut rows: Vec<SnapshotEntry> = Vec::new();
    let outcome = emit_tree(
        edges,
        ads,
        "part:0",
        &mut rows,
        DEFAULT_MAX_SNAPSHOT_ENTRIES,
        5,
        false,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .expect("emit");
    (walked_listings(rows), outcome)
}

#[test]
fn tree_snapshot_rebuilds_from_edges() {
    // A small tree: root (record 5) holds dir "etc" + two files; "etc"
    // holds a file, a deleted file, and one name of a hard-linked record
    // that is also named under root. One orphan points at a parent that is
    // unreachable from root and must not surface.
    let edges = vec![
        edge(64, 5, "etc", NodeKind::Dir, false, "part:0"),
        edge(65, 5, "aaa.txt", NodeKind::File, false, "part:0"),
        edge(100, 64, "hosts", NodeKind::File, false, "ntfs:part:0:64"),
        edge(101, 64, "old.txt", NodeKind::File, true, "ntfs:part:0:64"),
        edge(200, 5, "link_a", NodeKind::File, false, "part:0"),
        edge(200, 64, "link_b", NodeKind::File, false, "ntfs:part:0:64"),
        edge(300, 999, "orphan", NodeKind::File, false, "ntfs:part:0:999"),
    ];
    let (snap, built) = emitted_tree(edges, Vec::new());
    assert!(!built.truncated);
    // Six reachable edges; the orphan under parent 999 is dropped.
    assert_eq!(built.entry_count, 6);

    // Root listing: dirs first, then files by case-insensitive name.
    let root: Vec<String> = snap
        .children("part:0")
        .expect("root")
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert_eq!(root, vec!["etc", "aaa.txt", "link_a"]);

    // Subdirectory listing, same ordering; the deleted file is a leaf.
    let etc = snap.children("ntfs:part:0:64").expect("etc");
    let names: Vec<&str> = etc.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, vec!["hosts", "link_b", "old.txt"]);
    assert!(etc.iter().find(|n| n.name == "old.txt").unwrap().deleted);

    // The orphan never becomes browsable.
    assert!(!snap.covers("ntfs:part:0:999"));

    // Paths are reconstructed through the tree; the hard-linked record
    // surfaces under both of its parents with the right per-edge name.
    let hosts = snap
        .entries
        .iter()
        .find(|e| e.node.name == "hosts")
        .unwrap();
    assert_eq!(hosts.path, "/etc/hosts");
    let link_a = snap.entries.iter().find(|e| e.path == "/link_a").unwrap();
    assert_eq!(link_a.node.id, "ntfs:part:0:200");
    let link_b = snap
        .entries
        .iter()
        .find(|e| e.path == "/etc/link_b")
        .unwrap();
    assert_eq!(link_b.node.id, "ntfs:part:0:200");
}

#[test]
fn tree_snapshot_stops_at_the_entry_cap() {
    let edges = vec![
        edge(64, 5, "a.txt", NodeKind::File, false, "part:0"),
        edge(65, 5, "b.txt", NodeKind::File, false, "part:0"),
        edge(66, 5, "c.txt", NodeKind::File, false, "part:0"),
    ];
    let mut rows: Vec<SnapshotEntry> = Vec::new();
    let outcome = emit_tree(
        edges,
        Vec::new(),
        "part:0",
        &mut rows,
        2,
        5,
        false,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .expect("emit");
    assert_eq!(
        outcome,
        WalkOutcome {
            entry_count: 2,
            truncated: true
        }
    );
    assert_eq!(rows.len(), 2);
}

#[test]
fn tree_snapshot_bakes_ads_pseudo_rows() {
    // root (5) → "hosts" file (record 64) carrying one named ADS.
    let edges = vec![edge(64, 5, "hosts", NodeKind::File, false, "part:0")];
    let ads = vec![NtfsAdsStream {
        record_number: 64,
        name: "secret".to_string(),
        size: 1234,
    }];
    let (snap, built) = emitted_tree(edges, ads);
    // The owner plus its one pseudo-row.
    assert_eq!(built.entry_count, 2);

    let root = snap.children("part:0").expect("root");

    let owner = root.iter().find(|n| n.name == "hosts").expect("owner");
    assert!(owner.has_snapshot, "owner should be flagged");
    assert_eq!(owner.id, "ntfs:part:0:64");

    let ads_row = root
        .iter()
        .find(|n| n.id.starts_with("ntfs-ads:"))
        .expect("ads pseudo-row");
    assert_eq!(
        ads_row.id,
        format!("ntfs-ads:part:0:64:{}", hex::encode("secret"))
    );
    assert_eq!(ads_row.parent_id.as_deref(), Some("ntfs:part:0:64"));
    assert_eq!(ads_row.kind, NodeKind::File);
    assert_eq!(ads_row.size, 1234);
    assert!(!ads_row.has_snapshot);
    assert!(ads_row.name.starts_with("hosts:secret"));

    // The pseudo-row's id round-trips through the ADS-id parser.
    let (_source, record, stream) =
        crate::core::filesystem::volumes::ntfs::parse_ntfs_ads_id(&ads_row.id)
            .expect("parse ads id");
    assert_eq!(record, 64);
    assert_eq!(stream, "secret");
}

#[test]
fn tree_snapshot_bakes_root_directory_ads() {
    // The volume root (record 5) carries a named ADS but has no edge of its
    // own — the classic `\:secret.txt` hiding spot. It must surface as a
    // top-level pseudo-row under the volume root key. (Regression: directory
    // ADS, especially the root's, were previously dropped by the scan + the
    // File-only gate in the builder.)
    let edges = vec![edge(64, 5, "readme.txt", NodeKind::File, false, "part:0")];
    let ads = vec![NtfsAdsStream {
        record_number: 5,
        name: "多个密码记录.txt".to_string(),
        size: 23,
    }];
    let (snap, built) = emitted_tree(edges, ads);
    // The "readme.txt" file plus root's one stream pseudo-row.
    assert_eq!(built.entry_count, 2);

    let root = snap.children("part:0").expect("root");

    let ads_row = root
        .iter()
        .find(|n| n.id.starts_with("ntfs-ads:"))
        .expect("root ads pseudo-row");
    assert_eq!(
        ads_row.id,
        format!("ntfs-ads:part:0:5:{}", hex::encode("多个密码记录.txt"))
    );
    // Filed directly under the volume root key, so it lists at top level.
    assert_eq!(ads_row.parent_id.as_deref(), Some("part:0"));
    assert_eq!(ads_row.kind, NodeKind::File);
    assert_eq!(ads_row.size, 23);
    assert_eq!(ads_row.inode, Some(5));
    assert!(ads_row.name.starts_with(":多个密码记录.txt"));

    // Round-trips through the ADS-id parser back to root record 5.
    let (_source, record, stream) =
        crate::core::filesystem::volumes::ntfs::parse_ntfs_ads_id(&ads_row.id)
            .expect("parse ads id");
    assert_eq!(record, 5);
    assert_eq!(stream, "多个密码记录.txt");
}
