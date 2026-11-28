//! Containers opened from in-memory "parent" files must read exactly like the
//! same fixtures opened from their host paths.

use super::*;
use crate::core::common::error::{code_of, ErrorCode};
use crate::core::common::ids::NodeId;
use crate::core::evidence::nested::tests::{fixture_files, memory_container, MemoryFile};

fn vendor(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("vendor")
        .join(relative)
}

fn origin(name: &str) -> NestedOrigin {
    NestedOrigin {
        parent_image_id: ImageId::new("parent"),
        node_id: NodeId::new(format!("node:{name}")),
        directory_id: Some(NodeId::new("dir")),
        name: name.into(),
    }
}

/// A host RAW image standing in as the parent whose source files the nested
/// image inherits.
fn parent_image(directory: &tempfile::TempDir) -> DiskImage {
    let path = directory.path().join("parent.raw");
    std::fs::write(&path, vec![0u8; 4096]).expect("write parent");
    DiskImage::open(&path).expect("open parent")
}

fn open_nested(
    selected: &str,
    files: Vec<Arc<MemoryFile>>,
    parent: &DiskImage,
) -> anyhow::Result<DiskImage> {
    DiskImage::open_nested(
        "nested-test",
        origin(selected),
        memory_container(selected, files),
        parent,
        &|_| {},
        &tokio_util::sync::CancellationToken::new(),
    )
}

fn assert_same_bytes(host: &DiskImage, nested: &DiskImage) {
    assert_eq!(nested.len(), host.len());
    assert_eq!(nested.sector_size, host.sector_size);
    assert_eq!(nested.partitions, host.partitions);
    let length = host.len();
    let step = 1u64 << 20;
    let mut offset = 0u64;
    while offset < length {
        let want = step.min(length - offset) as usize;
        assert_eq!(
            nested.read_range(offset, want).expect("nested read"),
            host.read_range(offset, want).expect("host read"),
            "bytes differ at {offset:#x}"
        );
        offset += want as u64;
    }
    for offset in [1, 511, 4093, length.saturating_sub(17)] {
        assert_eq!(
            nested.read_range(offset, 777).expect("nested read"),
            host.read_range(offset, 777).expect("host read"),
            "unaligned bytes differ at {offset:#x}"
        );
    }
}

#[test]
fn nested_ewf_sets_read_like_the_host_set() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let data = vendor("ewf/tests/data");
    for (first, prefix) in [
        ("multiseg_v1.E01", "multiseg_v1."),
        ("ntfs_sample.E01", "ntfs_sample."),
        ("zeros_128s.Ex01", "zeros_128s.Ex01"),
    ] {
        let host = DiskImage::open(data.join(first)).expect("open host EWF");
        let files = fixture_files(&data, prefix);
        let segment_bytes: u64 = files.iter().map(|file| file.len()).sum();
        let nested = open_nested(first, files, &parent).expect("open nested EWF");
        assert_eq!(nested.info().source_format, ImageFormat::Ewf, "{first}");
        assert_eq!(nested.on_disk_bytes, Some(segment_bytes), "{first}");
        assert_eq!(
            nested
                .ewf_acquiry
                .as_ref()
                .and_then(|info| info.stored_md5.clone()),
            host.ewf_acquiry
                .as_ref()
                .and_then(|info| info.stored_md5.clone()),
            "{first}"
        );
        assert_eq!(
            nested
                .ewf_acquiry
                .as_ref()
                .and_then(|info| info.segment_count),
            host.ewf_acquiry
                .as_ref()
                .and_then(|info| info.segment_count),
            "{first}"
        );
        let info = nested.info();
        assert_eq!(info.nested, Some(origin(first)));
        assert!(info
            .path
            .starts_with(crate::core::evidence::nested::NESTED_PREFIX));
        assert_same_bytes(&host, &nested);
    }
}

#[test]
fn later_ewf_segments_point_at_the_first_segment() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let files = fixture_files(&vendor("ewf/tests/data"), "multiseg_v1.");
    let error = open_nested("multiseg_v1.E03", files, &parent).expect_err("later segment");
    assert!(
        format!("{error:#}").contains("multiseg_v1.E01"),
        "{error:#}"
    );
}

#[test]
fn nested_vmdk_layouts_read_like_the_host() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let data = vendor("vmdk/tests/data");
    for (selected, prefix, host_path) in [
        ("dfvfs_ext2.vmdk", "dfvfs_ext2", "dfvfs_ext2.vmdk"),
        ("stream_opt.vmdk", "stream_opt", "stream_opt.vmdk"),
        ("mono_flat.vmdk", "mono_flat", "mono_flat.vmdk"),
        // A flat extent opens through the descriptor that references it.
        ("mono_flat-flat.vmdk", "mono_flat", "mono_flat.vmdk"),
        ("flat.vmdk", "flat", "flat.vmdk"),
        ("tw_sparse.vmdk", "tw_sparse", "tw_sparse.vmdk"),
    ] {
        let host = DiskImage::open(data.join(host_path)).expect("open host VMDK");
        let nested =
            open_nested(selected, fixture_files(&data, prefix), &parent).expect("open nested VMDK");
        assert_eq!(nested.info().source_format, ImageFormat::Vmdk, "{selected}");
        assert_same_bytes(&host, &nested);
    }
}

#[test]
fn nested_vhd_qcow_and_split_raw_read_like_the_host() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    for (directory, selected, format) in [
        ("vhd/tests/data", "fixed.vhd", ImageFormat::Vhd),
        ("vhd/tests/data", "minimal.vhd", ImageFormat::Vhd),
        ("qcow2/tests", "test.qcow2", ImageFormat::Qcow2),
        ("qcow2/tests/data", "v3-deflate.qcow", ImageFormat::Qcow2),
    ] {
        let data = vendor(directory);
        let host = DiskImage::open(data.join(selected)).expect("open host image");
        let nested = open_nested(selected, fixture_files(&data, selected), &parent)
            .expect("open nested image");
        assert_eq!(nested.info().source_format, format, "{selected}");
        assert_same_bytes(&host, &nested);
    }

    let bytes = (0..300_000u32)
        .map(|value| (value % 251) as u8)
        .collect::<Vec<_>>();
    let members = vec![
        MemoryFile::new("disk.001", bytes[..100_000].to_vec()),
        MemoryFile::new("disk.002", bytes[100_000..250_000].to_vec()),
        MemoryFile::new("disk.003", bytes[250_000..].to_vec()),
    ];
    let host_path = temporary.path().join("joined.raw");
    std::fs::write(&host_path, &bytes).expect("write joined RAW");
    let host = DiskImage::open(&host_path).expect("open joined RAW");
    let nested = open_nested("disk.001", members, &parent).expect("open split RAW");
    assert_eq!(nested.info().source_format, ImageFormat::Raw);
    assert_eq!(nested.on_disk_bytes, Some(bytes.len() as u64));
    assert_same_bytes(&host, &nested);
}

#[test]
fn unreadable_parent_ranges_become_bad_regions_of_the_nested_image() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let bytes = vec![0xA5u8; 16 * 1024];
    let file = MemoryFile::with_unreadable("disk.raw", bytes, 4096..4608);
    let nested = open_nested("disk.raw", vec![file], &parent).expect("open nested RAW");
    let (read, faults) = nested.read_range_traced(0, 8192).expect("tolerant read");
    assert_eq!(
        faults,
        vec![BadRegion {
            offset: 4096,
            len: 512
        }]
    );
    assert!(read[4096..4608].iter().all(|byte| *byte == 0));
    assert!(read[..4096]
        .iter()
        .chain(&read[4608..])
        .all(|byte| *byte == 0xA5));
    assert!(nested.has_bad_region_in_range(4096, 1));
}

#[test]
fn logical_containers_are_refused_explicitly() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    for name in [
        "export.zip",
        "bundle.7z",
        "image.ad1",
        "phone.tar.gz",
        "backup.ab",
    ] {
        let error =
            open_nested(name, vec![MemoryFile::new(name, vec![0; 1024])], &parent).expect_err(name);
        assert_eq!(
            code_of(&error),
            Some(ErrorCode::UnsupportedFormat),
            "{name}"
        );
    }
}

#[test]
fn nested_images_inherit_the_parent_source_files() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let nested = open_nested(
        "disk.raw",
        vec![MemoryFile::new("disk.raw", vec![0; 4096])],
        &parent,
    )
    .expect("open nested RAW");
    assert_eq!(
        nested.source_file_stability_snapshots_at_open(),
        parent.source_file_stability_snapshots_at_open()
    );
    nested
        .validate_source_file_stable()
        .expect("parent unchanged");
    // Windows refuses to rewrite a mapped file; the nested image keeps only
    // the parent's snapshots.
    drop(parent);
    std::fs::write(temporary.path().join("parent.raw"), vec![1u8; 8192]).expect("change parent");
    let error = nested
        .validate_source_file_stable()
        .expect_err("parent changed");
    assert_eq!(code_of(&error), Some(ErrorCode::SourceChanged));
}
