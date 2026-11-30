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

/// A DMG holding a small free partition and a main HFS partition of patterned
/// bytes with an all-zero stretch, compressed in 256 KiB runs.
fn dmg_fixture(checksums: bool) -> (Vec<u8>, Vec<u8>) {
    let mut main = (0..3 * 1024 * 1024 + 1000u32)
        .map(|value| ((value / 3) % 251) as u8 ^ (value >> 12) as u8)
        .collect::<Vec<_>>();
    main[600_000..1_200_000].fill(0);
    let mut dmg = Vec::new();
    let mut writer = udif::DmgWriter::new(std::io::Cursor::new(&mut dmg))
        .chunk_size(256 * 1024)
        .skip_checksums(!checksums);
    writer
        .add_partition("Apple_Free", &[7; 4096])
        .expect("free partition");
    writer
        .add_partition("Apple_HFS", &main)
        .expect("main partition");
    writer.finish().expect("finish DMG");
    let mut reader = udif::DmgReader::new(std::io::Cursor::new(&dmg)).expect("parse DMG");
    let id = reader.main_partition_id().expect("main partition");
    let mut extracted = Vec::new();
    reader
        .decompress_partition_to(id, &mut extracted)
        .expect("extract main partition");
    (dmg, extracted)
}

#[test]
fn dmg_images_read_their_main_partition_on_demand_from_host_and_nested_files() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let (dmg, extracted) = dmg_fixture(true);
    let path = temporary.path().join("image.dmg");
    std::fs::write(&path, &dmg).expect("write DMG");

    let host = DiskImage::open(&path).expect("open host DMG");
    assert_eq!(host.info().source_format, ImageFormat::Dmg);
    assert_eq!(host.len(), extracted.len() as u64);
    assert_eq!(host.on_disk_bytes, Some(dmg.len() as u64));
    // A hash-sized read decodes every run straight into the buffer.
    let mut whole = vec![0xA5u8; 16 * 1024 * 1024];
    let filled = host.read_into(0, &mut whole).expect("bulk read");
    assert_eq!(&whole[..filled], &extracted[..]);
    for (offset, len) in [
        (0, 512),
        (262_143, 3),
        (600_000, 70_000),
        (1_000_000, 2_000_000),
    ] {
        assert_eq!(
            host.read_range(offset, len).expect("host read"),
            &extracted[offset as usize..offset as usize + len],
            "{offset:#x}"
        );
    }

    let nested = open_nested(
        "image.dmg",
        vec![MemoryFile::new("image.dmg", dmg)],
        &parent,
    )
    .expect("open nested DMG");
    assert_eq!(nested.info().source_format, ImageFormat::Dmg);
    assert_same_bytes(&host, &nested);
}

#[test]
fn unreadable_dmg_runs_become_bad_regions_of_the_partition() {
    let temporary = tempfile::tempdir().expect("tempdir");
    let parent = parent_image(&temporary);
    let (dmg, extracted) = dmg_fixture(false);
    let reader = udif::DmgReader::new(std::io::Cursor::new(&dmg)).expect("parse DMG");
    let id = reader.main_partition_id().expect("main partition");
    let second = reader
        .partitions()
        .iter()
        .find(|partition| partition.id == id)
        .map(|partition| partition.block_map.block_runs[1].clone())
        .expect("second run of the main partition");
    let stored = second.compressed_offset + 10;
    let file = MemoryFile::with_unreadable("image.dmg", dmg, stored..stored + 1);
    let nested = open_nested("image.dmg", vec![file], &parent).expect("open nested DMG");

    let (read, faults) = nested
        .read_range_traced(0, extracted.len())
        .expect("tolerant read");
    let run = 256 * 1024;
    assert_eq!(
        faults,
        vec![BadRegion {
            offset: run as u64,
            len: run as u64
        }]
    );
    assert!(read[run..2 * run].iter().all(|byte| *byte == 0));
    assert_eq!(&read[..run], &extracted[..run]);
    assert_eq!(&read[2 * run..], &extracted[2 * run..]);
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
