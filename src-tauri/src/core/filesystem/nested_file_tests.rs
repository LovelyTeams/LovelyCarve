//! An EWF set stored on a FAT volume opens in place through the parent's
//! filesystem reads and reads like the same set opened from host files.

use std::path::Path;

use md5::{Digest, Md5};

use super::*;
use crate::core::evidence::image::ImageFormat;

fn fixture_directory() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/ewf/tests/data")
}

/// A whole-disk FAT volume holding `files` in the directory `case`.
fn fat_volume(path: &Path, files: &[(String, Vec<u8>)]) {
    use fatfs::Write as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .expect("create volume");
    file.set_len(48 << 20).expect("size volume");
    let mut storage = fatfs::StdIoWrapper::new(file);
    fatfs::format_volume(&mut storage, fatfs::FormatVolumeOptions::new()).expect("format FAT");
    let filesystem = fatfs::FileSystem::new(storage, fatfs::FsOptions::new()).expect("mount FAT");
    {
        let directory = filesystem
            .root_dir()
            .create_dir("case")
            .expect("create case");
        for (name, bytes) in files {
            let mut output = directory.create_file(name).expect("create file");
            output.write_all(bytes).expect("write file");
        }
    }
    filesystem.unmount().expect("unmount FAT");
}

fn listed<'a>(entries: &'a [FsNode], name: &str) -> &'a FsNode {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

#[test]
fn an_ewf_set_on_a_fat_volume_reads_in_place() {
    let data = fixture_directory();
    let mut segments = std::fs::read_dir(&data)
        .expect("fixtures")
        .map(|entry| entry.expect("fixture").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("multiseg_v1.E"))
        })
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned();
            (name, std::fs::read(&path).expect("read segment"))
        })
        .collect::<Vec<_>>();
    segments.sort();
    let temporary = tempfile::tempdir().expect("tempdir");
    let volume = temporary.path().join("volume.raw");
    fat_volume(&volume, &segments);

    let parent = Arc::new(EvidenceSession::open(&volume).expect("open FAT volume"));
    let root = format!(
        "part:{}",
        parent.partitions.first().expect("FAT partition").id
    );
    let mut session = FsSession::new(&parent);
    let case = listed(&session.children(&root).expect("list root"), "case").clone();
    let first = listed(
        &session.children(&case.id).expect("list case"),
        "multiseg_v1.E01",
    )
    .clone();
    drop(session);

    let origin = NestedOrigin {
        parent_image_id: parent.id.clone(),
        node_id: NodeId::new(first.id.clone()),
        directory_id: Some(NodeId::new(case.id.clone())),
        name: first.name.clone(),
    };
    let nested = open_image(
        ImageId::new("nested"),
        &parent,
        origin.clone(),
        &|_| {},
        &CancellationToken::new(),
    )
    .expect("open nested EWF");
    let host = DiskImage::open(data.join("multiseg_v1.E01")).expect("open host EWF");

    assert_eq!(nested.info().source_format, ImageFormat::Ewf);
    assert_eq!(nested.info().nested, Some(origin));
    assert_eq!(nested.len(), host.len());
    assert_eq!(nested.partitions, host.partitions);
    let segment_bytes: u64 = segments.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    assert_eq!(nested.on_disk_bytes, Some(segment_bytes));

    // The full logical stream hashes to the vendored reader's `ewfverify`
    // ground truth for this set (`vendor/ewf/tests/extended_corpus.rs`).
    let mut digest = Md5::new();
    let mut offset = 0u64;
    while offset < nested.len() {
        let want = (4u64 << 20).min(nested.len() - offset) as usize;
        let (bytes, faults) = nested.read_range_traced(offset, want).expect("nested read");
        assert!(faults.is_empty(), "synthesized bytes at {offset:#x}");
        assert_eq!(bytes, host.read_range(offset, want).expect("host read"));
        digest.update(&bytes);
        offset += want as u64;
    }
    assert_eq!(
        hex::encode(digest.finalize()),
        "2692f3177a389e58906b5c9080aa1add"
    );
    // Its identity is its locator and the parent's host file, not the fixture's.
    assert_ne!(nested.evidence_fingerprint(), host.evidence_fingerprint());
}

#[test]
fn an_image_on_an_hfsplus_volume_reads_in_place() {
    let content: Vec<u8> = (0..300_000u32).map(|index| (index % 251) as u8).collect();
    let mut builder = ::hfsplus::testutil::HfsPlusImageBuilder::new();
    builder.add_file("disk.raw", &content, 0o644);
    let temporary = tempfile::tempdir().expect("tempdir");
    let volume = temporary.path().join("volume.raw");
    std::fs::write(&volume, builder.build()).expect("write volume");
    let parent = Arc::new(EvidenceSession::open(&volume).expect("open HFS+ volume"));
    let root = format!(
        "part:{}",
        parent.partitions.first().expect("HFS+ partition").id
    );
    let file = listed(
        &FsSession::new(&parent).children(&root).expect("list root"),
        "disk.raw",
    )
    .clone();

    let origin = NestedOrigin {
        parent_image_id: parent.id.clone(),
        node_id: NodeId::new(file.id),
        directory_id: Some(NodeId::new(root)),
        name: file.name,
    };
    let image = open_image(
        ImageId::new("nested"),
        &parent,
        origin,
        &|_| {},
        &CancellationToken::new(),
    )
    .expect("open nested RAW");
    assert_eq!(image.len(), content.len() as u64);
    for (offset, length) in [(0, content.len()), (299_000, 1000), (65_530, 10)] {
        let bytes = image
            .read_range(offset as u64, length)
            .expect("nested read");
        assert!(bytes == content[offset..offset + length], "at {offset}");
    }
}

#[test]
fn directories_and_unknown_nodes_do_not_open_as_containers() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let volume = temporary.path().join("volume.raw");
    fat_volume(&volume, &[("note.txt".into(), b"not an image".to_vec())]);
    let parent = Arc::new(EvidenceSession::open(&volume).expect("open FAT volume"));
    let root = format!(
        "part:{}",
        parent.partitions.first().expect("FAT partition").id
    );
    let case = listed(
        &FsSession::new(&parent).children(&root).expect("list root"),
        "case",
    )
    .clone();

    let directory = NestedOrigin {
        parent_image_id: parent.id.clone(),
        node_id: NodeId::new(case.id.clone()),
        directory_id: Some(NodeId::new(root)),
        name: case.name.clone(),
    };
    let error = open_container(&parent, &directory).expect_err("a directory");
    assert!(
        format!("{error:#}").contains("not a regular file"),
        "{error:#}"
    );

    // A small text file still opens, as RAW, like any file the host would open.
    let note = listed(
        &FsSession::new(&parent)
            .children(&case.id)
            .expect("list case"),
        "note.txt",
    )
    .clone();
    let origin = NestedOrigin {
        parent_image_id: parent.id.clone(),
        node_id: NodeId::new(note.id),
        directory_id: Some(NodeId::new(case.id)),
        name: note.name,
    };
    let image = open_image(
        ImageId::new("note"),
        &parent,
        origin,
        &|_| {},
        &CancellationToken::new(),
    )
    .expect("open note as RAW");
    assert_eq!(image.info().source_format, ImageFormat::Raw);
    assert_eq!(image.read_range(0, 64).expect("read note"), b"not an image");
}
