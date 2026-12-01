use super::*;
use crate::core::evidence::image::DiskImage;
use crate::core::filesystem::tree::fs_tree::{self, NodeKind};
use std::fs::File;
use std::io::Write;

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
    let output = directory.path().join("bcachefs.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("nilfs2.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("ocfs2.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("gfs2.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("befs.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
            let output = directory
                .path()
                .join(format!("{}.dirz", key.replace(':', "_")));
            let built = volume_snapshot::build_volume_snapshot(
                &image,
                key,
                &output,
                1000,
                "2026-01-01T00:00:00Z".into(),
                &CancellationToken::new(),
                &mut |_| {},
            )
            .unwrap();
            assert!(!built.truncated);
            let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("reiserfs.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("hfs.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("jfs.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("minix.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    let output = directory.path().join("udf.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "part:0",
        &output,
        1000,
        "2026-01-01T00:00:00Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(!built.truncated);
    let snapshot = volume_snapshot::load_snapshot(&output).unwrap();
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
    use crate::core::catalog::filedb::filedb_store::{self, IndexSource};
    use crate::core::catalog::volume_index;
    use volume_snapshot::{
        SnapshotEntry, SnapshotHeader, VolumeSnapshot, VolumeSnapshotBuilt, SNAPSHOT_SCHEMA,
    };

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
    let built_at = "2026-01-01T00:00:00.000Z";
    let header = SnapshotHeader {
        schema_version: SNAPSHOT_SCHEMA,
        volume_key: "root".into(),
        image_id: image.id.clone().into(),
        source_volume_size: image.len(),
        built_at: built_at.into(),
    };
    let staged = case.staging_dir().join("old.dirz");
    let mut encoder = zstd::stream::write::Encoder::new(File::create(&staged).unwrap(), 1).unwrap();
    volume_snapshot::write_snapshot_header(&mut encoder, &header).unwrap();
    for entry in &entries {
        volume_snapshot::write_snapshot_entry(&mut encoder, entry, &mut Vec::new()).unwrap();
    }
    encoder.finish().unwrap();
    let old = VolumeSnapshotBuilt {
        header: header.clone(),
        file_name: String::new(),
        entry_count: entries.len() as u64,
        truncated: false,
    };
    case.publish_snapshot(
        &staged,
        case::snapshot_publication(0, &old, &legacy_fingerprint),
    )
    .unwrap();
    let old_index = case.staging_dir().join("old.db");
    filedb_store::build_index_from_entries(
        &entries,
        &old_index,
        &IndexSource {
            image_id: &image.id,
            volume_key: "root",
            vol_id: 0,
            built_at,
            fingerprint: &legacy_fingerprint,
            truncated: false,
        },
    )
    .unwrap();
    assert!(case
        .publish_index(&image.id, "root", built_at, &old_index)
        .unwrap());
    case.install_snapshot(Arc::new(VolumeSnapshot::new(header, entries.to_vec())));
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
    assert!(case.covering_snapshot(&image.id, "zip:").is_none());
    let live = fs_tree::children_for_image(&image, "zip:")
        .unwrap()
        .into_iter()
        .find(|entry| entry.id == node.id)
        .unwrap();
    assert_eq!(
        serde_json::to_value(live).unwrap(),
        serde_json::to_value(&node).unwrap()
    );

    let staged = case.staging_dir().join("rebuilt.dirz");
    let built = volume_snapshot::build_volume_snapshot(
        &image,
        "root",
        &staged,
        100,
        "2026-10-15T00:00:00.000Z".into(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    let snapshot = volume_snapshot::load_snapshot(&staged).unwrap();
    assert!(snapshot
        .children("zip:")
        .unwrap()
        .iter()
        .any(|entry| entry.id == node.id && entry.name == node.name && entry.kind == node.kind));
    let staged_index = case.staging_dir().join("rebuilt.db");
    filedb_store::build_index(
        &staged,
        &staged_index,
        &IndexSource {
            image_id: &image.id,
            volume_key: "root",
            vol_id: 0,
            built_at: &built.header.built_at,
            fingerprint: &fingerprint,
            truncated: false,
        },
        None,
        None,
    )
    .unwrap();
    case.publish_snapshot(&staged, case::snapshot_publication(0, &built, &fingerprint))
        .unwrap();
    assert!(case
        .publish_index(&image.id, "root", &built.header.built_at, &staged_index)
        .unwrap());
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
    let snapshot = |volume_key: &str| {
        volume_snapshot::build_volume_snapshot(
            &image,
            volume_key,
            &directory
                .path()
                .join(format!("{}.dirz", volume_key.replace(':', "-"))),
            1000,
            "2026-01-01T00:00:00Z".into(),
            &CancellationToken::new(),
            &mut |_| {},
        )
    };
    let built = snapshot("part:0").unwrap();
    assert!(!built.truncated);
    let index = volume_snapshot::load_snapshot(&directory.path().join("part-0.dirz")).unwrap();
    let files: Vec<_> = index
        .children("part:0")
        .unwrap()
        .iter()
        .filter(|node| node.kind == NodeKind::File && !node.id.starts_with("unalloc:"))
        .map(|node| node.name.clone())
        .collect();
    assert_eq!(files, vec!["hello.txt"]);
    let error = snapshot("part:1").unwrap_err();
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
