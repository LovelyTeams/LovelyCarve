use super::*;
use crate::core::catalog::snapshot::volume_snapshot::{
    self, test_support::walked_snapshot, SnapshotEntry, VolumeSnapshot, WalkOutcome,
};
use crate::core::evidence::image::DiskImage;
use crate::core::filesystem::tree::fs_tree::{self, NodeKind};
use std::fs::File;
use std::io::Write;

/// The listings a walk of `volume_key` hands over, capped at 1000 rows, and
/// what the walk reported.
fn walked(
    image: &Arc<EvidenceSession>,
    volume_key: &str,
) -> anyhow::Result<(VolumeSnapshot, WalkOutcome)> {
    let mut rows: Vec<SnapshotEntry> = Vec::new();
    let outcome = volume_snapshot::walk_volume(
        image,
        volume_key,
        &mut rows,
        1000,
        &CancellationToken::new(),
        &mut |_| {},
    )?;
    Ok((walked_snapshot(volume_key, rows), outcome))
}

#[test]
fn bcachefs_snapshot_keeps_same_inode_numbers_in_separate_native_views() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/bcachefs-reader/tests/fixtures/invented.zlib")
            .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("bcachefs.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    for name in ["sv", "snap"] {
        let directory = live.iter().find(|node| node.name == name).unwrap();
        assert_eq!(directory.inode, Some(6000));
        let current = fs_tree::children_for_image(&image, &directory.id).unwrap();
        assert_eq!(
            serde_json::to_value(snapshot.children(&directory.id).unwrap()).unwrap(),
            serde_json::to_value(current).unwrap()
        );
    }
}

#[test]
fn nilfs2_auto_snapshot_preserves_aliases_and_posix_time_roles() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/nilfs2-reader/tests/fixtures/invented-1024.zlib")
            .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("nilfs2.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let big = live.iter().find(|node| node.name == "hello").unwrap();
    let alias = live.iter().find(|node| node.name == "alias").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
    assert!(big.timestamps.created.is_none());
    assert!(big.timestamps.accessed.is_none());
    assert!(big.timestamps.mft_changed.is_some());
    assert_eq!(
        big.timestamps.modified.as_deref(),
        Some("1960-01-01T00:00:00.000000456Z")
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested");
}

#[test]
fn ocfs2_auto_snapshot_preserves_aliases_and_posix_time_roles() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/ocfs2-reader/tests/fixtures/plain.zlib").as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("ocfs2.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let big = live.iter().find(|node| node.name == "hello").unwrap();
    let alias = live.iter().find(|node| node.name == "alias").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
    assert!(big.timestamps.created.is_none());
    assert!(big.timestamps.mft_changed.is_some());
    assert_eq!(
        big.timestamps.accessed.as_deref(),
        Some("1960-01-01T00:00:00.000000123Z")
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested");
}

#[test]
fn gfs2_auto_snapshot_preserves_aliases_and_posix_time_roles() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/gfs2-reader/tests/fixtures/invented-4096.zlib")
            .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("gfs2.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let big = live.iter().find(|node| node.name == "hello").unwrap();
    let alias = live.iter().find(|node| node.name == "hardlink").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
    assert!(big.timestamps.created.is_none());
    assert!(big.timestamps.mft_changed.is_some());
    assert_eq!(
        big.timestamps.accessed.as_deref(),
        Some("1960-01-01T00:00:00.000000123Z")
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested");
}

#[test]
fn befs_auto_snapshot_preserves_native_paths_aliases_and_recorded_time_roles() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/befs-reader/tests/fixtures/be-4096-2560.zlib")
            .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("befs.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let big = live.iter().find(|node| node.name == "big.bin").unwrap();
    let alias = live.iter().find(|node| node.name == "alias.bin").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
    assert_eq!(
        big.timestamps.created.as_deref(),
        Some("1960-01-01T00:00:00Z")
    );
    assert!(big.timestamps.mft_changed.is_none());
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested.txt");
    assert!(live.iter().any(|node| node.name == "中文\\evidence"));
}

#[test]
fn amiga_auto_snapshot_preserves_alias_edges_and_local_dates() {
    use std::io::Read;
    for (fixture, keys) in [
        (
            include_bytes!("../../../../../vendor/amiga-reader/tests/fixtures/links-dos3.zlib")
                .as_slice(),
            vec!["part:0"],
        ),
        (
            include_bytes!("../../../../../vendor/amiga-reader/tests/fixtures/rdb-multiblock.zlib")
                .as_slice(),
            vec!["part:0", "part:1", "part:3"],
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        flate2::read::ZlibDecoder::new(fixture)
            .read_to_end(&mut bytes)
            .unwrap();
        let source = directory.path().join("amiga.hdf");
        std::fs::write(&source, bytes).unwrap();
        let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
        assert_eq!(browsable_volume_keys(&image), keys);
        for key in keys {
            let (snapshot, built) = walked(&image, key).unwrap();
            assert!(!built.truncated);
            let live = fs_tree::children_for_image(&image, key).unwrap();
            assert_eq!(
                serde_json::to_value(snapshot.children(key).unwrap()).unwrap(),
                serde_json::to_value(&live).unwrap()
            );
            let sub = live.iter().find(|node| node.name == "sub").unwrap();
            assert_eq!(snapshot.children(&sub.id).unwrap().len(), 101);
            let big = live.iter().find(|node| node.name == "Café.bin").unwrap();
            let modified = big.timestamps.modified.as_deref().unwrap();
            assert!(chrono::DateTime::parse_from_rfc3339(modified).is_err());
            assert!(modified.ends_with("59.980"));
            if let Some(alias) = live.iter().find(|node| node.name == "alias.bin") {
                assert_eq!(big.inode, alias.inode);
                assert_ne!(big.id, alias.id);
                assert_ne!(big.timestamps.modified, alias.timestamps.modified);
                let linked = live.iter().find(|node| node.name == "dirlink").unwrap();
                assert_eq!(snapshot.children(&linked.id).unwrap().len(), 101);
            }
        }
    }
}

#[test]
fn reiserfs_auto_snapshot_preserves_native_names_and_hardlink_edges() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!(
            "../../../../../vendor/reiserfs-reader/tests/fixtures/v36-4096-relocated.zlib"
        )
        .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("reiserfs.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested");
    let big = live.iter().find(|node| node.name == "big.bin").unwrap();
    let alias = live.iter().find(|node| node.name == "alias.bin").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
    assert!(live.iter().any(|node| node.name == "中文\\evidence"));
}

#[test]
fn classic_hfs_auto_snapshot_preserves_native_paths_and_local_timestamps() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/classic-hfs/tests/fixtures/fragmented-1024.zlib")
            .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("hfs.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested.txt");
    let big = live.iter().find(|node| node.name == "Café.bin").unwrap();
    let modified = big.timestamps.modified.as_deref().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(modified).is_err());
    assert!(chrono::NaiveDateTime::parse_from_str(modified, "%Y-%m-%dT%H:%M:%S").is_ok());
}

#[test]
fn jfs_auto_snapshot_preserves_native_names_multiple_iags_and_hardlink_edges() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!(
            "../../../../../vendor/jfs-reader/tests/fixtures/multi-iag-4096-indexed.zlib"
        )
        .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("jfs.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested.txt");
    let big = live.iter().find(|node| node.name == "big.bin").unwrap();
    let alias = live.iter().find(|node| node.name == "alias.bin").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
}

#[test]
fn minix_auto_snapshot_preserves_native_paths_and_hardlink_identity() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/minix-reader/tests/fixtures/v3-60-1024-0-le.zlib")
            .as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("minix.img");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "nested.txt");
    let big = live.iter().find(|node| node.name == "big.bin").unwrap();
    let alias = live.iter().find(|node| node.name == "alias.bin").unwrap();
    assert_eq!(big.inode, alias.inode);
    assert_ne!(big.id, alias.id);
}

#[test]
fn udf_auto_snapshot_preserves_live_tree_and_persisted_node_identity() {
    use std::io::Read;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(
        include_bytes!("../../../../../vendor/lamfold-udf/tests/fixtures/udf102.zlib").as_slice(),
    )
    .read_to_end(&mut bytes)
    .unwrap();
    let source = directory.path().join("source.iso");
    std::fs::write(&source, bytes).unwrap();
    let image = Arc::new(EvidenceSession::from(DiskImage::open(&source).unwrap()));
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (snapshot, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let live = fs_tree::children_for_image(&image, "part:0").unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.children("part:0").unwrap()).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let sub = live.iter().find(|node| node.name == "sub").unwrap();
    assert_eq!(snapshot.children(&sub.id).unwrap()[0].name, "inner.txt");
}

fn backup_view_fixture(format: ImageFormat) -> (tempfile::TempDir, DiskImage) {
    let directory = tempfile::tempdir().unwrap();
    let backup = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/android-backup/abe-v1.ab"),
    )
    .unwrap();
    let path = match format {
        ImageFormat::Zip => {
            let path = directory.path().join("phone.zip");
            let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("QQ(com.tencent.mobileqq).BAK", options)
                .unwrap();
            writer.write_all(&backup).unwrap();
            writer.start_file("ordinary.bak", options).unwrap();
            writer.write_all(b"opaque database backup").unwrap();
            writer
                .add_directory("real-directory.bak/", options)
                .unwrap();
            writer.finish().unwrap();
            path
        }
        ImageFormat::Folder => {
            let path = directory.path().join("phone");
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("QQ(com.tencent.mobileqq).BAK"), backup).unwrap();
            std::fs::write(path.join("ordinary.bak"), b"opaque database backup").unwrap();
            std::fs::create_dir(path.join("real-directory.bak")).unwrap();
            path
        }
        _ => panic!("backup fixture requires ZIP or folder"),
    };
    let image = DiskImage::open_with_id("phone", path).unwrap();
    (directory, image)
}

#[test]
fn backup_directories_hide_suffixes_keep_ids_and_can_be_entered() {
    for format in [ImageFormat::Zip, ImageFormat::Folder] {
        let (_directory, image) = backup_view_fixture(format);
        let image = Arc::new(EvidenceSession::from(image));
        let root = fs_tree::children_for_image(&image, "root")
            .unwrap()
            .remove(0);
        let nodes = fs_tree::children_for_image(&image, &root.id).unwrap();
        let backup = nodes
            .iter()
            .find(|node| node.name == "QQ(com.tencent.mobileqq)")
            .unwrap();
        assert_eq!(backup.kind, NodeKind::Dir);
        assert!(backup
            .id
            .ends_with(&hex::encode("QQ(com.tencent.mobileqq).BAK")));
        assert!(nodes
            .iter()
            .any(|node| node.name == "ordinary.bak" && node.kind == NodeKind::File));
        assert!(nodes
            .iter()
            .any(|node| node.name == "real-directory.bak" && node.kind == NodeKind::Dir));
        let apps = fs_tree::children_for_image(&image, &backup.id)
            .unwrap()
            .remove(0);
        assert_eq!((apps.name.as_str(), apps.kind), ("apps", NodeKind::Dir));
        let package = fs_tree::children_for_image(&image, &apps.id)
            .unwrap()
            .remove(0);
        let database = fs_tree::children_for_image(&image, &package.id)
            .unwrap()
            .remove(0);
        let file = fs_tree::children_for_image(&image, &database.id)
            .unwrap()
            .remove(0);
        assert_eq!(fs_tree::read_file(&image, &file.id).unwrap(), b"payload");
    }
}

#[test]
fn old_file_only_backup_index_is_retired_before_browsing_and_rebuilt_as_directories() {
    use crate::commands::filesystem::filesystem_snapshot_index::{
        case_index_targets, IndexCoverage,
    };
    use crate::core::casework::case::test_support::case_with_evidence;
    use crate::core::catalog::volume_index::{self, IndexSource};

    let (_source, mut disk) = backup_view_fixture(ImageFormat::Zip);
    // Reproduce the pre-expansion fingerprint without changing source identity.
    let projection = disk.zip.take();
    let legacy_fingerprint = disk.evidence_fingerprint();
    disk.zip = projection;
    let fingerprint = disk.evidence_fingerprint();
    assert_ne!(fingerprint, legacy_fingerprint);
    assert_eq!(
        DiskImage::open_with_id("other-runtime-id", &disk.path)
            .unwrap()
            .evidence_fingerprint(),
        fingerprint
    );
    let image = Arc::new(EvidenceSession::from(disk));
    let case_directory = tempfile::tempdir().unwrap();
    let mut case = case_with_evidence(case_directory.path(), &image.id);
    let node = fs_tree::children_for_image(&image, "zip:")
        .unwrap()
        .into_iter()
        .find(|node| node.name == "QQ(com.tencent.mobileqq)")
        .unwrap();
    let mut old_node = node.clone();
    old_node.kind = NodeKind::File;
    old_node.name.push_str(".BAK");
    let entries = [
        SnapshotEntry {
            parent: "root".into(),
            node: fs_tree::children_for_image(&image, "root")
                .unwrap()
                .remove(0),
            path: "/phone.zip".into(),
        },
        SnapshotEntry {
            parent: "zip:".into(),
            node: old_node,
            path: "/phone.zip/QQ(com.tencent.mobileqq).BAK".into(),
        },
    ];
    let publication = |built_at: &str, fingerprint: &str, entry_count: u64| VolumePublication {
        image_id: image.id.to_string(),
        volume_key: "root".into(),
        vol_id: 0,
        source_size: image.len(),
        fingerprint: fingerprint.to_string(),
        index_file: String::new(),
        built_at: built_at.to_string(),
        entry_count,
        truncated: false,
    };

    // What a build before the expansion published: the backup as one file.
    let built_at = "2026-01-01T00:00:00.000Z";
    let old = volume_index::index_entries(
        entries.iter().cloned(),
        &IndexSource {
            image_id: &image.id,
            volume_key: "root",
            vol_id: 0,
            built_at,
            fingerprint: &legacy_fingerprint,
            truncated: false,
        },
        image.len(),
    )
    .unwrap();
    let staged = volume_index::staged_index_path(&case.staging_dir(), "root");
    volume_index::write_verified(&old, &staged).unwrap();
    assert!(matches!(
        case.publish_volume(
            &staged,
            publication(built_at, &legacy_fingerprint, entries.len() as u64)
        )
        .unwrap(),
        VolumePublish::Published(_)
    ));
    // An index of the same projection kept in memory goes with it.
    case.install_memory_index(Arc::new(old.into_index().unwrap()));
    let old_targets = case_index_targets(&case, &image, &image.id, IndexCoverage::Any);
    assert_eq!(old_targets.len(), 1);
    assert_eq!(
        volume_index::children(&old_targets[0].open().unwrap(), "zip:")
            .unwrap()
            .unwrap()[0]
            .kind,
        NodeKind::File
    );

    retire_outdated_backup_views(&mut case, &image).unwrap();
    assert!(case_index_targets(&case, &image, &image.id, IndexCoverage::Any).is_empty());
    assert!(case.memory_index(&image.id, "root").is_none());
    let live = fs_tree::children_for_image(&image, "zip:")
        .unwrap()
        .into_iter()
        .find(|entry| entry.id == node.id)
        .unwrap();
    assert_eq!(
        serde_json::to_value(live).unwrap(),
        serde_json::to_value(&node).unwrap()
    );

    // A walk of the expanded view lists the backup as a directory.
    let rebuilt_at = "2026-10-15T00:00:00.000Z";
    let walked = volume_index::walk_volume_index(
        &image,
        &IndexSource {
            image_id: &image.id,
            volume_key: "root",
            vol_id: 0,
            built_at: rebuilt_at,
            fingerprint: &fingerprint,
            truncated: false,
        },
        100,
        &CancellationToken::new(),
        &mut |_| {},
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(walked.source_volume_size, image.len());
    let staged = volume_index::staged_index_path(&case.staging_dir(), "root");
    volume_index::write_verified(&walked.built, &staged).unwrap();
    assert!(matches!(
        case.publish_volume(
            &staged,
            publication(rebuilt_at, &fingerprint, walked.entry_count)
        )
        .unwrap(),
        VolumePublish::Published(_)
    ));
    retire_outdated_backup_views(&mut case, &image).unwrap();
    let targets = case_index_targets(&case, &image, &image.id, IndexCoverage::Any);
    assert_eq!(targets.len(), 1);
    assert!(volume_index::children(&targets[0].open().unwrap(), "zip:")
        .unwrap()
        .unwrap()
        .iter()
        .any(|entry| entry.id == node.id && entry.name == node.name && entry.kind == node.kind));
}

#[test]
fn assembled_btrfs_set_is_indexed_once_through_its_first_device() {
    let directory = tempfile::tempdir().unwrap();
    let image = crate::core::filesystem::volumes::btrfs::test_support::assembled_striped_set(
        directory.path(),
    );
    assert_eq!(browsable_volume_keys(&image), vec!["part:0"]);
    let (index, built) = walked(&image, "part:0").unwrap();
    assert!(!built.truncated);
    let files: Vec<_> = index
        .children("part:0")
        .unwrap()
        .iter()
        .filter(|node| node.kind == NodeKind::File && !node.id.starts_with("unalloc:"))
        .map(|node| node.name.clone())
        .collect();
    assert_eq!(files, vec!["hello.txt"]);
    let error = walked(&image, "part:1").unwrap_err();
    assert!(format!("{error:#}").contains("part:0"), "{error:#}");
}

#[test]
fn lvm_partition_is_auto_snapshot_supported() {
    assert!(snapshot_supported_plain_partition(PartitionKind::Lvm));
}

#[test]
fn non_browsable_partition_kinds_are_not_auto_snapshotted() {
    for kind in [
        PartitionKind::Apm,
        PartitionKind::BiosBoot,
        PartitionKind::Bsd,
        PartitionKind::Extended,
        PartitionKind::Luks,
        PartitionKind::Mdadm,
        PartitionKind::Swap,
        PartitionKind::Unknown,
    ] {
        assert!(!snapshot_supported_plain_partition(kind), "{kind:?}");
    }
}
