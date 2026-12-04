use std::{io::Write, sync::Arc};

use super::*;
use crate::core::evidence::image::BadRegion;
use crate::core::evidence::partitions::PartitionKind;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::FsSession;
use crate::core::filesystem::volumes::file_layout::tests::assert_session_reads;

const NAME: &str = "ABCDEFGHIJKLMN\u{1f600}.bin";
pub(super) const HEAP: usize = 26;

pub(super) fn fixture(contiguous: bool, valid_length: u64) -> Vec<u8> {
    let mut bytes = vec![0; (HEAP + 128) * 512];
    let boot = &mut bytes[..512];
    boot[..3].copy_from_slice(&[0xeb, 0x76, 0x90]);
    boot[3..11].copy_from_slice(b"EXFAT   ");
    boot[72..80].copy_from_slice(&((HEAP + 128) as u64).to_le_bytes());
    boot[80..84].copy_from_slice(&24u32.to_le_bytes());
    boot[84..88].copy_from_slice(&2u32.to_le_bytes());
    boot[88..92].copy_from_slice(&(HEAP as u32).to_le_bytes());
    boot[92..96].copy_from_slice(&128u32.to_le_bytes());
    boot[96..100].copy_from_slice(&2u32.to_le_bytes());
    boot[100..104].copy_from_slice(&0x12345678u32.to_le_bytes());
    boot[104..106].copy_from_slice(&0x100u16.to_le_bytes());
    boot[108] = 9;
    boot[110] = 1;
    boot[510..512].copy_from_slice(&[0x55, 0xaa]);
    for (cluster, next) in [
        (0, 0xfffffff8u32),
        (1, 0xffffffff),
        (2, 0xffffffff),
        (3, 0xffffffff),
        (4, 0xffffffff),
        (5, 8),
        (8, 6),
        (6, 0xffffffff),
    ] {
        let offset = 24 * 512 + cluster * 4;
        bytes[offset..offset + 4].copy_from_slice(&next.to_le_bytes());
    }
    let root = &mut bytes[HEAP * 512..(HEAP + 1) * 512];
    // Required bitmap and upcase records.
    for (slot, kind, cluster, length) in [(0, 0x81, 3u32, 16u64), (1, 0x82, 4, 2)] {
        let entry = &mut root[slot * 32..slot * 32 + 32];
        entry[0] = kind;
        entry[20..24].copy_from_slice(&cluster.to_le_bytes());
        entry[24..32].copy_from_slice(&length.to_le_bytes());
    }
    root[64] = 0x83;
    root[65] = 2;
    root[66..70].copy_from_slice(&[b'L', 0, b'C', 0]);
    let file = &mut root[96..128];
    file[0] = 0x85;
    file[1] = 3;
    file[4..6].copy_from_slice(&0x23u16.to_le_bytes());
    let time = (44u32 << 25) | (1 << 21) | (2 << 16) | (3 << 11) | (4 << 5) | 3;
    file[8..12].copy_from_slice(&time.to_le_bytes());
    file[20] = 123;
    file[22] = 0xec; // valid UTC-5
    let name: Vec<u16> = NAME.encode_utf16().collect();
    let stream = &mut root[128..160];
    stream[0] = 0xc0;
    stream[1] = if contiguous { 3 } else { 1 };
    stream[3] = name.len() as u8;
    stream[8..16].copy_from_slice(&valid_length.to_le_bytes());
    stream[20..24].copy_from_slice(&5u32.to_le_bytes());
    stream[24..32].copy_from_slice(&1100u64.to_le_bytes());
    for (index, chunk) in name.chunks(15).enumerate() {
        let slot = &mut root[160 + index * 32..192 + index * 32];
        slot[0] = 0xc1;
        for (index, unit) in chunk.iter().enumerate() {
            slot[2 + index * 2..4 + index * 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    for (cluster, value) in if contiguous {
        [(5, 0x11), (6, 0x22), (7, 0x33)]
    } else {
        [(5, 0x11), (8, 0x22), (6, 0x33)]
    } {
        bytes[(HEAP + cluster - 2) * 512..(HEAP + cluster - 1) * 512].fill(value);
    }
    bytes
}

/// The entries of a directory or file in adjacent clusters.
pub(super) fn entry_set(name: &str, attributes: u8, cluster: u32, length: u64) -> Vec<u8> {
    let mut set = vec![0; 96];
    set[..5].copy_from_slice(&[0x85, 2, 0, 0, attributes]);
    set[32..36].copy_from_slice(&[0xc0, 3, 0, name.len() as u8]);
    set[40..48].copy_from_slice(&length.to_le_bytes());
    set[52..56].copy_from_slice(&cluster.to_le_bytes());
    set[56..64].copy_from_slice(&length.to_le_bytes());
    set[64] = 0xc1;
    for (index, character) in name.bytes().enumerate() {
        set[66 + index * 2] = character;
    }
    set
}

/// `set` with a Vendor Extension and a Vendor Allocation entry at its end.
fn with_vendor_entries(mut set: Vec<u8>) -> Vec<u8> {
    let mut entries = [0; 64];
    entries[0] = 0xe0;
    entries[32..34].copy_from_slice(&[0xe1, 1]);
    set[1] += 2;
    set.extend(entries);
    set
}

/// Five files and an unused entry, which fill a cluster of a directory.
fn full_cluster() -> Vec<u8> {
    let files = ["0", "1", "2", "3", "4"].map(|name| entry_set(name, 0x20, 5, 4));
    let mut cluster = files.concat();
    cluster.resize(512, 1);
    cluster
}

fn open(bytes: &[u8]) -> (tempfile::NamedTempFile, Result<ExfatVolume>) {
    let mut temporary = tempfile::NamedTempFile::new().unwrap();
    temporary.write_all(bytes).unwrap();
    temporary.flush().unwrap();
    let image = Arc::new(DiskImage::open(temporary.path()).unwrap());
    let partition = Partition {
        id: 0,
        kind: PartitionKind::ExFat,
        start_lba: 0,
        length_lba: bytes.len() as u64 / image.sector_size as u64,
        label: None,
        unique_guid: None,
        amiga_geometry: None,
        member_of: None,
    };
    (temporary, ExfatVolume::open(image, &partition))
}

#[test]
fn exfat_fragmented_contiguous_and_uninitialized_reads_match() {
    for contiguous in [false, true] {
        for valid_length in [0, 700, 1100] {
            let bytes = fixture(contiguous, valid_length);
            let (temporary, volume) = open(&bytes);
            let volume = volume.unwrap();
            let mut expected = [vec![0x11; 512], vec![0x22; 512], vec![0x33; 76]].concat();
            expected[valid_length as usize..].fill(0);
            let path = format!("/{NAME}");
            assert_eq!(volume.read_file(&path, usize::MAX).unwrap(), expected);
            for (offset, length) in [
                (0, 0),
                (510, 40),
                (690, 50),
                (1020, 300),
                (1100, 1),
                (u64::MAX, 5),
            ] {
                let start = (offset as usize).min(expected.len());
                let end = start.saturating_add(length).min(expected.len());
                assert_eq!(
                    volume.read_file_range(&path, offset, length).unwrap(),
                    expected[start..end]
                );
            }
            let mut stream = Vec::new();
            assert_eq!(
                volume
                    .stream_file(&path, 512, |chunk| {
                        stream.extend_from_slice(chunk);
                        Ok(())
                    })
                    .unwrap(),
                1100
            );
            assert_eq!(stream, expected);
            let metadata = volume.file_metadata(&path).unwrap();
            assert_eq!(
                (
                    metadata.attributes,
                    metadata.entry_offset,
                    metadata.size,
                    metadata.valid_data_length
                ),
                (0x23, (HEAP * 512 + 96) as u64, 1100, valid_length)
            );
            assert_eq!(
                metadata.timestamps.created.as_deref(),
                Some("2024-01-02T08:04:07.230+00:00")
            );
            assert_eq!(
                volume.volume_metadata().unwrap(),
                ExfatVolumeMetadata {
                    label: Some("LC".into()),
                    serial_number: 0x12345678,
                    cluster_size: 512
                }
            );
            let stat = volume.file_stat(&path, "test").unwrap();
            assert_eq!(stat.data_runs.len(), if contiguous { 1 } else { 3 });
            assert_eq!(
                stat.data_runs.iter().map(|run| run.length).sum::<u64>(),
                1100
            );
            assert_eq!(volume.children("").unwrap()[0].inode, stat.inode);
            assert_eq!(std::fs::read(temporary.path()).unwrap(), bytes);
        }
    }
}

#[test]
fn exfat_files_read_alike_on_every_session_path() {
    for contiguous in [false, true] {
        for valid_length in [0, 700, 1100] {
            let mut expected = [vec![0x11; 512], vec![0x22; 512], vec![0x33; 76]].concat();
            expected[valid_length as usize..].fill(0);
            let (temporary, _volume) = open(&fixture(contiguous, valid_length));
            assert_session_reads(temporary.path(), &expected);
        }
    }
}

#[test]
fn exfat_reads_report_damaged_metadata_every_time() {
    let mut bytes = fixture(false, 1100);
    let root = HEAP * 512 + 224;
    bytes[root..root + 96].copy_from_slice(&entry_set("A", 0x10, 12, 1024));
    bytes[(HEAP + 10) * 512..(HEAP + 11) * 512].copy_from_slice(&full_cluster());
    // The links of the last two clusters, then the end of /A, cannot be read.
    for (missing, used) in [(25, 8), (HEAP + 11, 32)] {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("disk.bin"), &bytes).unwrap();
        std::fs::write(directory.path().join("missing.bin"), []).unwrap();
        let behind = missing + 1;
        let descriptor = format!(
            "# Disk DescriptorFile\ncreateType=\"monolithicFlat\"\n\
             RW {missing} FLAT \"disk.bin\" 0\nRW 1 FLAT \"missing.bin\" 0\n\
             RW {} FLAT \"disk.bin\" {behind}\n",
            HEAP + 128 - behind
        );
        let path = directory.path().join("disk.vmdk");
        std::fs::write(&path, descriptor).unwrap();
        let image = Arc::new(EvidenceSession::open(&path).unwrap());
        let mut session = FsSession::new(&image);
        for name in ["0", "1", "0", "4"] {
            let id = format!("exfat:part:0:{}", hex::encode(format!("/A/{name}")));
            let (read, report) =
                image.collect_read_faults(|| session.read_range_direct(&id, 2, 9).unwrap());
            assert_eq!(read.unwrap(), [0x11; 2]);
            let damaged = BadRegion {
                offset: missing as u64 * 512,
                len: used,
            };
            assert_eq!(report.bad_regions, [damaged]);
        }
    }
}

#[test]
fn exfat_directories_stay_apart_while_one_after_the_other_is_listed() {
    let directory = |name, cluster| entry_set(name, 0x10, cluster, 512);
    let file = |name| entry_set(name, 0x20, 0, 0);
    let mut bytes = fixture(true, 1100);
    for (offset, sets) in [
        (224, [directory("A", 12), directory("B", 14)]),
        (10 * 512, [directory("AA", 13), file("a")]),
        (11 * 512, [file("aa"), file("aaa")]),
        (12 * 512, [file("b"), file("bb")]),
    ] {
        let offset = HEAP * 512 + offset;
        bytes[offset..offset + 192].copy_from_slice(&sets.concat());
    }
    let (_temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    for _ in 0..2 {
        for (path, expected) in [
            ("/A", ["AA", "a"]),
            ("/A/AA", ["aa", "aaa"]),
            ("/B", ["b", "bb"]),
            ("/A/AA", ["aa", "aaa"]),
            ("/A", ["AA", "a"]),
        ] {
            let nodes = volume.children_with_deleted(path).unwrap();
            let names: Vec<_> = nodes.into_iter().map(|node| node.name).collect();
            assert_eq!(names, expected);
            assert!(volume.children("/A/missing").is_err());
        }
    }
}

#[test]
fn exfat_directories_without_an_end_marker_end_with_their_clusters() {
    let mut bytes = fixture(true, 1100);
    let (root_end, directory_end) = ((HEAP + 1) * 512, (HEAP + 11) * 512);
    let mut sets = [entry_set("A", 0x10, 12, 512), entry_set("b", 0x20, 0, 0)].concat();
    sets.resize(288, 1);
    bytes[root_end - 288..root_end].copy_from_slice(&sets);
    bytes[directory_end - 512..directory_end].copy_from_slice(&full_cluster());
    let (_temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    for (path, expected) in [
        ("", &["A", NAME, "b"][..]),
        ("/A", &["0", "1", "2", "3", "4"]),
    ] {
        let nodes = volume.children_with_deleted(path).unwrap();
        let names: Vec<_> = nodes.into_iter().map(|node| node.name).collect();
        assert_eq!(names, expected);
    }
    assert_eq!(volume.read_file("/A/4", 9).unwrap(), [0x11; 4]);

    // The rest of an entry set cannot be missing.
    let file = &entry_set("c", 0x20, 0, 0)[..32];
    bytes[directory_end - 32..directory_end].copy_from_slice(file);
    let (_temporary, volume) = open(&bytes);
    assert!(volume.unwrap().children("/A").is_err());
    bytes[root_end - 32..root_end].copy_from_slice(file);
    let (_temporary, volume) = open(&bytes);
    assert!(volume.is_err());
}

#[test]
fn exfat_benign_entries_and_directories_without_clusters_are_read() {
    let file = |name, cluster| with_vendor_entries(entry_set(name, 0x20, cluster, 4));
    let deleted = |name, entries| {
        let mut set = file(name, 6);
        for entry in set.chunks_exact_mut(32).take(entries) {
            entry[0] &= 0x7f;
        }
        set
    };
    let mut volume_guid = vec![0; 32];
    volume_guid[0] = 0xa0;
    let extended = with_vendor_entries(entry_set("A", 0x10, 12, 512));
    let empty = entry_set("E", 0x10, 0, 0);
    // Linux before 6.3 deletes a file without its vendor entries.
    let files = [file("a", 5), deleted("b", 5), deleted("c", 3)];
    let mut bytes = fixture(true, 1100);
    let (root, directory) = (HEAP * 512 + 224, (HEAP + 10) * 512);
    bytes[root..root + 288].copy_from_slice(&[volume_guid, extended, empty].concat());
    bytes[directory..directory + 480].copy_from_slice(&files.concat());

    let (temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    for (path, expected) in [
        ("", &[("A", false), ("E", false), (NAME, false)][..]),
        ("/A", &[("a", false), ("b", true), ("c", true)]),
        ("/E", &[]),
    ] {
        let nodes = volume.children_with_deleted_strict(path).unwrap();
        let listed = nodes.iter().map(|node| (node.name.as_str(), node.deleted));
        assert_eq!(listed.collect::<Vec<_>>(), expected);
    }
    let image = Arc::new(EvidenceSession::open(temporary.path()).unwrap());
    let mut session = FsSession::new(&image);
    let nodes = volume.children_with_deleted_strict("/A").unwrap();
    for (node, content) in nodes.iter().zip([0x11, 0x22, 0x22]) {
        let read = session.read_range_direct(&node.id, 0, 9).unwrap();
        assert_eq!(read.unwrap(), [content; 4]);
    }

    // Critical entries have to be known.
    bytes[directory + 96] = 0xc2;
    let (_temporary, volume) = open(&bytes);
    assert!(volume.unwrap().children("/A").is_err());
    bytes[root] = 0x84;
    let (_temporary, volume) = open(&bytes);
    assert!(volume.is_err());
}

#[test]
fn exfat_names_that_differ_in_case_only_keep_their_content() {
    let mut bytes = fixture(true, 1100);
    let root = HEAP * 512 + 224;
    let files = [("a.TXT", 5), ("A.txt", 6)].map(|(name, at)| entry_set(name, 0x20, at, 4));
    bytes[root..root + 192].copy_from_slice(&files.concat());
    let (_temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    // Case is ignored for a name that no file has.
    for (path, content) in [("/a.TXT", 0x11), ("/A.txt", 0x22), ("/a.txt", 0x11)] {
        assert_eq!(volume.read_file(path, 9).unwrap(), [content; 4]);
    }
}

#[test]
fn exfat_rejects_cyclic_bad_short_and_out_of_bounds_chains() {
    for next in [5, 0xffffffffu32, 0xfffffff7, 0, 5000] {
        let mut bytes = fixture(false, 1100);
        bytes[24 * 512 + 8 * 4..24 * 512 + 8 * 4 + 4].copy_from_slice(&next.to_le_bytes());
        let (_temporary, volume) = open(&bytes);
        assert!(volume.is_err());
    }
    let mut bytes = fixture(true, 1100);
    bytes[HEAP * 512 + 148..HEAP * 512 + 152].copy_from_slice(&129u32.to_le_bytes());
    let (_temporary, volume) = open(&bytes);
    assert!(volume.is_err());
}

#[test]
fn exfat_deleted_records_keep_live_names_and_timestamp_precision() {
    let mut bytes = fixture(true, 1100);
    let start = HEAP * 512;
    let mut deleted = bytes[start + 96..start + 224].to_vec();
    for entry in deleted.chunks_exact_mut(32) {
        entry[0] &= 0x7f;
    }
    bytes[start + 224..start + 352].copy_from_slice(&deleted);
    bytes[start + 352..start + 480].copy_from_slice(&deleted);
    let (temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    let children = volume.children_with_deleted("").unwrap();
    assert_eq!(children.len(), 3);
    assert!(children[1].deleted && children[2].deleted);
    let image = Arc::new(EvidenceSession::open(temporary.path()).unwrap());
    let mounted = FsSession::new(&image).children_for_mount("part:0").unwrap();
    assert!(mounted.len() == 1 && !mounted[0].deleted);
    assert_eq!(
        children[0].timestamps.created,
        children[1].timestamps.created
    );
    assert_ne!(children[1].id, children[2].id);
}

#[test]
fn exfat_reads_backup_boot_without_modifying_primary() {
    let mut bytes = fixture(true, 1100);
    let boot: [u8; 512] = bytes[..512].try_into().unwrap();
    bytes[12 * 512..13 * 512].copy_from_slice(&boot);
    bytes[..512].fill(0);
    let (temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    assert_eq!(
        volume.read_file(&format!("/{NAME}"), 1).unwrap(),
        vec![0x11]
    );
    assert_eq!(volume.volume_metadata().unwrap().serial_number, 0x12345678);
    assert_eq!(std::fs::read(temporary.path()).unwrap(), bytes);
}

#[test]
fn exfat_no_fat_chain_directory_keeps_deleted_children() {
    let mut bytes = fixture(true, 1100);
    let root = HEAP * 512;
    let mut directory = bytes[root + 96..root + 224].to_vec();
    directory[4..6].copy_from_slice(&0x10u16.to_le_bytes());
    directory[40..48].copy_from_slice(&512u64.to_le_bytes());
    directory[52..56].copy_from_slice(&12u32.to_le_bytes());
    directory[56..64].copy_from_slice(&512u64.to_le_bytes());
    let mut deleted = bytes[root + 96..root + 224].to_vec();
    for entry in deleted.chunks_exact_mut(32) {
        entry[0] &= 0x7f;
    }
    bytes[root + 96..root + 224].copy_from_slice(&directory);
    let child_directory = (HEAP + 10) * 512;
    bytes[child_directory..child_directory + 128].copy_from_slice(&deleted);
    // FAT[12] is zero: traversal must use NoFatChain and directory DataLength.
    let (_temporary, volume) = open(&bytes);
    let volume = volume.unwrap();
    let nodes = volume.children_with_deleted(&format!("/{NAME}")).unwrap();
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].deleted);
    assert_eq!(nodes[0].name, NAME);
}

#[test]
fn recovery_exfat_deleted_files_export_logical_bytes() {
    use crate::core::filesystem::recovery::{self, RecoveryOptions, SectorRange};
    use tokio_util::sync::CancellationToken;
    for (contiguous, valid_length) in [
        (true, 0),
        (true, 700),
        (true, 1100),
        (false, 700),
        (false, 1100),
    ] {
        let mut bytes = fixture(contiguous, valid_length);
        for slot in [96, 128, 160, 192] {
            bytes[HEAP * 512 + slot] &= 0x7f;
        }
        let mut temporary = tempfile::NamedTempFile::new().unwrap();
        temporary.write_all(&bytes).unwrap();
        temporary.flush().unwrap();
        let image = Arc::new(EvidenceSession::open(temporary.path()).unwrap());
        let token = CancellationToken::new();
        let options = RecoveryOptions {
            fat: false,
            ntfs: false,
            exfat: true,
            include_existing: false,
        };
        let ranges = vec![SectorRange {
            start_sector: 0,
            sector_count: image.len() / image.sector_size as u64,
        }];
        let scanned = recovery::scan(
            &image,
            "scan".to_string(),
            options,
            ranges,
            &token,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(scanned.candidates.len(), 1, "{scanned:#?}");
        assert!(scanned.candidates[0].readable);
        let destination = tempfile::tempdir().unwrap();
        let exported = recovery::export::recover(
            &image,
            &scanned,
            &[scanned.candidates[0].id.clone()],
            destination.path(),
            &token,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(exported.recovered, 1);
        assert_eq!(exported.failed, 0);
        let outputs = recovery::tests::exported_files(&exported.directory);
        let folder = scanned.volumes[0]
            .partition
            .label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or("exFAT")
            .to_string();
        assert_eq!(
            outputs
                .iter()
                .map(|(relative, _)| relative.as_str())
                .collect::<Vec<_>>(),
            vec![format!("v0-{folder}/{NAME}")]
        );
        let mut expected = [vec![0x11; 512], vec![0x22; 512], vec![0x33; 76]].concat();
        expected[valid_length as usize..].fill(0);
        assert_eq!(std::fs::read(&outputs[0].1).unwrap(), expected);
    }
}
