//! Independent byte-built FAT fixtures, including deliberately broken chains.

use std::{io::Write, sync::Arc};

use super::*;
use crate::core::evidence::image::BadRegion;
use crate::core::evidence::partitions::{PartitionKind, SectorSource};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::read_file;
use crate::core::filesystem::volumes::file_layout::{tests::assert_session_reads, MAX_LAYOUTS};

#[derive(Clone, Copy)]
enum Format {
    Fat12,
    Fat16,
    Fat32,
}

struct Fixture {
    bytes: Vec<u8>,
    format: Format,
    sector_size: usize,
    fat_sector: usize,
    root_sector: usize,
    data_sector: usize,
}

impl Fixture {
    fn new(format: Format, sector_size: usize) -> Self {
        let (clusters, reserved, fat_sectors, root_sectors) = match format {
            Format::Fat12 => (400, 1, 2, 1),
            Format::Fat16 => (5000, 1, 20, 1),
            Format::Fat32 => (66_100, 32, 517, 0),
        };
        let fats = 2;
        let data_sector = reserved + fats * fat_sectors + root_sectors;
        let total_sectors = data_sector + clusters;
        let mut bytes = vec![0; total_sectors * sector_size];
        let boot = &mut bytes[..512];
        boot[..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
        boot[3..11].copy_from_slice(b"MSDOS5.0");
        boot[11..13].copy_from_slice(&(sector_size as u16).to_le_bytes());
        boot[13] = 1;
        boot[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
        boot[16] = fats as u8;
        boot[21] = 0xf8;
        boot[32..36].copy_from_slice(&(total_sectors as u32).to_le_bytes());
        let root_sector = if matches!(format, Format::Fat32) {
            boot[36..40].copy_from_slice(&(fat_sectors as u32).to_le_bytes());
            boot[40..42].copy_from_slice(&0x81u16.to_le_bytes()); // only FAT #1 is authoritative
            boot[44..48].copy_from_slice(&2u32.to_le_bytes());
            boot[48..50].copy_from_slice(&1u16.to_le_bytes());
            boot[50..52].copy_from_slice(&6u16.to_le_bytes());
            boot[66] = 0x29;
            boot[67..71].copy_from_slice(&0x12345678u32.to_le_bytes());
            boot[71..82].copy_from_slice(b"AUDIT      ");
            boot[82..90].copy_from_slice(b"FAT32   ");
            data_sector
        } else {
            boot[17..19].copy_from_slice(&((sector_size / 32) as u16).to_le_bytes());
            boot[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
            boot[38] = 0x29;
            boot[39..43].copy_from_slice(&0x12345678u32.to_le_bytes());
            boot[43..54].copy_from_slice(b"AUDIT      ");
            // The hint is deliberately misleading: classification must use cluster count.
            boot[54..62].copy_from_slice(b"FAT32   ");
            reserved + fats * fat_sectors
        };
        boot[510..512].copy_from_slice(&[0x55, 0xaa]);
        if matches!(format, Format::Fat32) {
            let fsinfo = &mut bytes[sector_size..2 * sector_size];
            fsinfo[..4].copy_from_slice(&0x41615252u32.to_le_bytes());
            fsinfo[484..488].copy_from_slice(&0x61417272u32.to_le_bytes());
            fsinfo[488..496].fill(0xff);
            fsinfo[508..512].copy_from_slice(&0xaa550000u32.to_le_bytes());
        }
        let mut fixture = Self {
            bytes,
            format,
            sector_size,
            fat_sector: reserved
                + if matches!(format, Format::Fat32) {
                    fat_sectors
                } else {
                    0
                },
            root_sector,
            data_sector,
        };
        fixture.set_link(0, 0xfffffff8);
        fixture.set_link(1, 0xffffffff);
        fixture.set_link(2, 0xffffffff);
        fixture.set_link(5, 8);
        fixture.set_link(8, 6);
        fixture.set_link(6, 0xffffffff);
        let entry = &mut fixture.bytes[root_sector * sector_size..root_sector * sector_size + 32];
        entry[..11].copy_from_slice(b"PAYLOAD BIN");
        entry[11] = 0x23;
        entry[13] = 123;
        entry[14..16].copy_from_slice(&((3u16 << 11) | (4 << 5) | 3).to_le_bytes());
        entry[16..18].copy_from_slice(&((44u16 << 9) | (1 << 5) | 2).to_le_bytes());
        entry[26..28].copy_from_slice(&5u16.to_le_bytes());
        entry[28..32].copy_from_slice(&1100u32.to_le_bytes());
        for (cluster, value) in [(5, 0x11), (8, 0x22), (6, 0x33)] {
            let offset = fixture.cluster_offset(cluster);
            fixture.bytes[offset..offset + sector_size].fill(value);
        }
        fixture
    }

    fn cluster_offset(&self, cluster: usize) -> usize {
        (self.data_sector + cluster - 2) * self.sector_size
    }
    fn set_link(&mut self, cluster: usize, value: u32) {
        let fat = self.fat_sector * self.sector_size;
        match self.format {
            Format::Fat32 => self.bytes[fat + cluster * 4..fat + cluster * 4 + 4]
                .copy_from_slice(&value.to_le_bytes()),
            Format::Fat16 => self.bytes[fat + cluster * 2..fat + cluster * 2 + 2]
                .copy_from_slice(&(value as u16).to_le_bytes()),
            Format::Fat12 => {
                let offset = fat + cluster * 3 / 2;
                let previous =
                    u16::from_le_bytes(self.bytes[offset..offset + 2].try_into().unwrap());
                let next = if cluster & 1 == 0 {
                    (previous & 0xf000) | (value as u16 & 0xfff)
                } else {
                    (previous & 0xf) | ((value as u16 & 0xfff) << 4)
                };
                self.bytes[offset..offset + 2].copy_from_slice(&next.to_le_bytes());
            }
        }
    }

    fn open(&self) -> (tempfile::NamedTempFile, FatVolume) {
        self.open_at(0)
    }

    fn open_at(&self, base_offset: usize) -> (tempfile::NamedTempFile, FatVolume) {
        assert!(base_offset.is_multiple_of(512));
        let mut temporary = tempfile::NamedTempFile::new().unwrap();
        temporary.write_all(&vec![0; base_offset]).unwrap();
        temporary.write_all(&self.bytes).unwrap();
        temporary.flush().unwrap();
        let image = Arc::new(DiskImage::open(temporary.path()).unwrap());
        let partition = self.partition(base_offset, image.sector_size);
        let volume = FatVolume::open(image, &partition).unwrap();
        (temporary, volume)
    }

    fn partition(&self, base_offset: usize, sector_size: usize) -> Partition {
        Partition {
            id: 0,
            kind: PartitionKind::Fat12,
            start_lba: (base_offset / sector_size) as u64,
            length_lba: (self.bytes.len() / sector_size) as u64,
            label: None,
            unique_guid: None,
            amiga_geometry: None,
            member_of: None,
        }
    }

    /// Opens the volume on a disk whose sector `unreadable` cannot be read.
    fn open_damaged(&self, unreadable: usize) -> (Arc<Disk>, FatVolume) {
        let disk = Arc::new(Disk {
            bytes: self.bytes.clone(),
            unreadable,
            reads: Mutex::default(),
        });
        let partition = self.partition(0, 512);
        let partitions = vec![partition.clone()];
        let source: Arc<dyn SectorSource + Send + Sync> = disk.clone();
        let image = DiskImage::from_assembled("fat".into(), source, partitions, 512).unwrap();
        let volume = FatVolume::open(Arc::new(image), &partition).unwrap();
        (disk, volume)
    }

    /// Writes a directory or the start of a file.
    fn write(&mut self, cluster: usize, content: &[u8]) {
        let offset = self.cluster_offset(cluster);
        self.bytes[offset..offset + content.len()].copy_from_slice(content);
    }

    /// Writes to the root directory, behind `PAYLOAD.BIN`.
    fn write_root(&mut self, records: &[u8]) {
        let offset = self.root_sector * self.sector_size + 32;
        self.bytes[offset..offset + records.len()].copy_from_slice(records);
    }
}

/// A disk that lists the sectors read from it.
struct Disk {
    bytes: Vec<u8>,
    unreadable: usize,
    reads: Mutex<Vec<usize>>,
}

impl SectorSource for Disk {
    fn read(&self, offset: u64, length: usize) -> Result<Vec<u8>> {
        Ok(self.read_traced(offset, length)?.0)
    }

    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_traced(&self, offset: u64, length: usize) -> Result<(Vec<u8>, Vec<BadRegion>)> {
        let offset = offset as usize;
        let mut bytes = self.bytes[offset..offset + length].to_vec();
        let mut faults = Vec::new();
        for sector in offset / 512..(offset + length).div_ceil(512) {
            self.reads.lock().push(sector);
            if sector == self.unreadable {
                let start = (sector * 512).max(offset);
                let end = (sector * 512 + 512).min(offset + length);
                bytes[start - offset..end - offset].fill(0);
                faults.push(BadRegion {
                    offset: start as u64,
                    len: (end - start) as u64,
                });
            }
        }
        Ok((bytes, faults))
    }
}

/// The records of a file or directory: its long name, if any, and the short one.
fn records(long: &str, short: &str, attributes: u8, cluster: u16, size: usize) -> Vec<u8> {
    let mut entry = [0; 32];
    let (name, extension) = short.split_once('.').unwrap_or((short, ""));
    entry[..11].copy_from_slice(format!("{name:8}{extension:3}").as_bytes());
    entry[11] = attributes;
    entry[26..28].copy_from_slice(&cluster.to_le_bytes());
    entry[28..].copy_from_slice(&(size as u32).to_le_bytes());
    let checksum = entry[..11]
        .iter()
        .fold(0u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte));
    let mut units: Vec<u16> = long.encode_utf16().collect();
    let parts = units.len().div_ceil(13);
    units.resize(parts * 13, 0);
    let mut records = Vec::new();
    for (index, part) in units.chunks(13).enumerate().rev() {
        let mut record = [0; 32];
        record[0] = index as u8 + if index + 1 == parts { 0x41 } else { 1 };
        record[11] = 0x0f;
        record[13] = checksum;
        let offsets = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        for (offset, unit) in offsets.into_iter().zip(part) {
            record[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        }
        records.extend(record);
    }
    records.extend(entry);
    records
}

#[test]
fn fat_variants_share_full_stream_range_and_metadata() {
    for (format, expected_format) in [
        (Format::Fat12, "FAT12"),
        (Format::Fat16, "FAT16"),
        (Format::Fat32, "FAT32"),
    ] {
        let fixture = Fixture::new(format, 512);
        let (temporary, volume) = fixture.open();
        let expected = [vec![0x11; 512], vec![0x22; 512], vec![0x33; 76]].concat();
        assert_eq!(
            volume.read_file("/payload.bin", usize::MAX).unwrap(),
            expected
        );
        for (offset, length) in [
            (0, 0),
            (0, 1),
            (510, 40),
            (1020, 300),
            (1100, 8),
            (u64::MAX, 3),
        ] {
            let start = (offset as usize).min(expected.len());
            let end = start.saturating_add(length).min(expected.len());
            assert_eq!(
                volume
                    .read_file_range("/PAYLOAD.BIN", offset, length)
                    .unwrap(),
                expected[start..end]
            );
        }
        let mut stream = Vec::new();
        assert_eq!(
            volume
                .stream_file("/PAYLOAD.BIN", 17, |bytes| {
                    stream.extend_from_slice(bytes);
                    Ok(())
                })
                .unwrap(),
            1100
        );
        assert_eq!(stream, expected);
        assert_eq!(volume.volume_metadata().unwrap().format, expected_format);
        let metadata = volume.file_metadata("/pAyLoAd.BiN").unwrap();
        assert_eq!(
            (metadata.attributes, metadata.size, metadata.entry_offset),
            (0x23, 1100, (fixture.root_sector * 512) as u64)
        );
        assert_eq!(
            metadata.timestamps.created.as_deref(),
            Some("2024-01-02T03:04:07.230")
        );
        let stat = volume.file_stat("/payload.bin", "test").unwrap();
        assert_eq!(stat.data_runs.len(), 3);
        assert_eq!(
            stat.data_runs.iter().map(|run| run.length).sum::<u64>(),
            1100
        );
        assert_eq!(volume.children("").unwrap()[0].inode, stat.inode);
        assert_eq!(
            std::fs::read(temporary.path()).unwrap(),
            fixture.bytes,
            "read-only access must preserve every byte"
        );
    }
}

#[test]
fn fat_files_read_alike_on_every_session_path() {
    let expected = [vec![0x11; 512], vec![0x44; 512], vec![0x33; 76]].concat();
    for format in [Format::Fat12, Format::Fat16, Format::Fat32] {
        let mut fixture = Fixture::new(format, 512);
        // In FAT12 the link of cluster 341 lies across two sectors.
        fixture.set_link(5, 341);
        fixture.set_link(341, 6);
        let cluster = fixture.cluster_offset(341);
        fixture.bytes[cluster..cluster + 512].fill(0x44);
        let (temporary, _volume) = fixture.open();
        assert_session_reads(temporary.path(), &expected);
    }
}

#[test]
fn fat_volumes_keep_a_bounded_number_of_file_layouts() {
    let (_temporary, volume) = Fixture::new(Format::Fat12, 512).open();
    for slashes in 0..=MAX_LAYOUTS {
        let path = format!("{}PAYLOAD.BIN", "/".repeat(slashes));
        assert_eq!(volume.read_file_range(&path, 1090, 20).unwrap(), [0x33; 10]);
    }
    assert_eq!(volume.layouts.lock().files.len(), 1);
}

#[test]
fn fat_finds_the_listed_name_before_the_first_alias_or_other_case() {
    let mut fixture = Fixture::new(Format::Fat12, 512);
    let mut listing = Vec::new();
    let offsets = [
        ("Übersicht.txt", "BERSIC~1.TXT"),
        ("übersicht.TXT", "OTHER.TXT"),
        ("", "SECOND.TXT"),
        ("second.txt", "SECOND~1.TXT"),
        ("bersic~1.txt", "LAST.TXT"),
    ]
    .map(|(long, short)| {
        listing.extend(records(long, short, 0x20, 0, 0));
        (fixture.root_sector * 512 + listing.len()) as u64
    });
    fixture.write_root(&listing);
    let (_temporary, volume) = fixture.open();
    for (name, file) in [
        ("Übersicht.txt", 0),
        ("ÜBERSICHT.TXT", 0),
        ("übersicht.TXT", 1),
        ("BERSIC~1.TXT", 0),
        ("bersic~1.txt", 4),
        ("other.txt", 1),
        ("Second.txt", 2),
        ("second.txt", 3),
        ("Second~1.Txt", 3),
        ("last.txt", 4),
    ] {
        // Alone, then after other files of the directory.
        for volume in [&fixture.open().1, &volume] {
            let metadata = volume.file_metadata(&format!("/{name}")).unwrap();
            assert_eq!(metadata.entry_offset, offsets[file], "{name}");
        }
    }
}

/// Asserts that the files in two directories read their own content, which is their
/// path, and that each directory lists its own files. `record` writes a name.
fn assert_names_stay_apart(
    directories: [(&str, [&str; 2]); 2],
    record: fn(&str, u8, u16, usize) -> Vec<u8>,
) {
    for format in [Format::Fat12, Format::Fat16, Format::Fat32] {
        let mut fixture = Fixture::new(format, 512);
        let mut root = Vec::new();
        let mut files = Vec::new();
        for (cluster, (directory, names)) in (10..).zip(directories) {
            let mut listing = Vec::new();
            for name in names {
                let path = format!("/{directory}/{name}");
                let content = 20 + files.len() as u16;
                listing.extend(record(name, 0x20, content, path.len()));
                fixture.write(content.into(), path.as_bytes());
                files.push(path);
            }
            let deleted = listing.len();
            listing.extend(records("", &format!("X{cluster}"), 0x20, 0, 0));
            listing[deleted] = 0xe5;
            fixture.write(cluster.into(), &listing);
            fixture.set_link(cluster.into(), 0xffffffff);
            root.extend(record(directory, 0x10, cluster, 0));
        }
        fixture.write_root(&root);
        let (_temporary, volume) = fixture.open();
        for path in files.iter().chain(files.iter().rev()) {
            // Alone, then after other files of the directory.
            for volume in [&fixture.open().1, &volume] {
                *volume.layouts.lock() = FileLayouts::default();
                assert_eq!(volume.read_file(path, 99).unwrap(), path.as_bytes());
            }
        }
        for (cluster, (directory, [first, second])) in (10..).zip(directories) {
            let nodes = volume.children_with_deleted(&format!("/{directory}"));
            let names = nodes.unwrap().into_iter().map(|node| node.name);
            let expected = [first, second, &format!("_{cluster}")];
            assert_eq!(names.collect::<Vec<_>>(), expected);
        }
    }
}

#[test]
fn fat_tells_names_apart_that_differ_in_case_only() {
    assert_names_stay_apart(
        [("a", ["x", "X"]), ("A", ["y", "Y"])],
        |name, attributes, cluster, size| {
            records(name, &cluster.to_string(), attributes, cluster, size)
        },
    );
}

#[test]
fn fat_tells_short_names_apart_that_are_not_ascii() {
    assert_names_stay_apart(
        [("图片", ["录音", "视频"]), ("视频", ["图片", "照片"])],
        |name, attributes, cluster, size| {
            let mut record = records("", "", attributes, cluster, size);
            let name = encoding_rs::GBK.encode(name).0;
            record[..name.len()].copy_from_slice(&name);
            record
        },
    );
}

#[test]
fn fat_takes_replacement_characters_for_themselves_only() {
    let mut fixture = Fixture::new(Format::Fat12, 512);
    let mut record = records("", "", 0x20, 0, 0);
    record[..3].copy_from_slice(b"\xcd\xbcA");
    fixture.write_root(&record);
    let (_temporary, volume) = fixture.open();
    for _ in 0..3 {
        *volume.layouts.lock() = FileLayouts::default();
        assert_eq!(volume.file_metadata("/图A").unwrap().name, "图A");
        assert_eq!(volume.file_metadata("/图a").unwrap().name, "图A");
        assert!(volume.file_metadata("/\u{fffd}\u{fffd}A").is_err());
    }
}

#[test]
fn fat_lists_deleted_files_of_directories_with_leftovers_in_their_entry() {
    for format in [Format::Fat12, Format::Fat16, Format::Fat32] {
        let mut fixture = Fixture::new(format, 512);
        let mut directory = records("", "A", 0x10, 10, 0);
        if !matches!(format, Format::Fat32) {
            // Only FAT32 has the high half of the cluster here.
            directory[20] = 7;
        }
        // The long name belongs to an entry that is gone.
        let long_name = &records("Long name", "B", 0x10, 0, 0)[..32];
        fixture.write_root(&[long_name, &directory].concat());
        let mut deleted = records("", "XGONE", 0x20, 0, 0);
        deleted[0] = 0xe5;
        fixture.write(10, &deleted);
        fixture.set_link(10, 0xffffffff);
        let (_temporary, volume) = fixture.open();
        let nodes = volume.children_with_deleted_strict("/A").unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!((nodes[0].name.as_str(), nodes[0].deleted), ("_GONE", true));
    }
}

#[test]
fn fat_directories_stay_apart_while_their_files_are_read_in_turn() {
    let directory = |name, cluster| records("", name, 0x10, cluster, 0);
    let file = |cluster, path: &str| records("", "X", 0x20, cluster, path.len());
    for format in [Format::Fat12, Format::Fat16, Format::Fat32] {
        let mut fixture = Fixture::new(format, 512);
        fixture.write_root(&[directory("A", 10), directory("B", 11), file(20, "/X")].concat());
        fixture.write(10, &[directory("AA", 12), file(21, "/A/X")].concat());
        fixture.write(11, &file(22, "/B/X"));
        fixture.write(12, &file(23, "/A/AA/X"));
        for (cluster, path) in [(20, "/X"), (21, "/A/X"), (22, "/B/X"), (23, "/A/AA/X")] {
            fixture.write(cluster, path.as_bytes());
        }
        let (_temporary, volume) = fixture.open();
        for _ in 0..3 {
            for path in ["/A/X", "/A/AA/X", "/B/X", "/A/AA/X", "/X", "/A/X"] {
                *volume.layouts.lock() = FileLayouts::default();
                assert_eq!(volume.read_file(path, 99).unwrap(), path.as_bytes());
            }
            for (path, expected) in [
                ("/A/Y", "FAT file not found: /A/Y"),
                ("/A", "FAT entry /A is not a regular file"),
                ("/C/X", "FAT directory /C/X: No such file or directory"),
                ("/A/X/X", "FAT directory /A/X/X: Invalid input"),
                ("/A/", "FAT path has no leaf: /A/"),
            ] {
                let error = volume.read_file(path, 99).unwrap_err();
                assert_eq!(error.to_string(), expected);
            }
        }
    }
}

/// `/A` has 20 files in the clusters 341 and 9. FAT32 has a backup boot sector.
fn two_cluster_directory(format: Format) -> Fixture {
    let mut fixture = Fixture::new(format, 512);
    if matches!(format, Format::Fat32) {
        fixture.bytes.copy_within(0..512, 6 * 512);
    }
    fixture.write_root(&records("", "A", 0x10, 341, 0));
    fixture.set_link(341, 9);
    fixture.set_link(9, 0xffffffff);
    let files = (0..20u8).map(|file| {
        fixture.write(20 + usize::from(file), &[file]);
        records("", &file.to_string(), 0x20, 20 + u16::from(file), 1)
    });
    let files: Vec<_> = files.collect();
    fixture.write(341, &files[..16].concat());
    fixture.write(9, &files[16..].concat());
    fixture
}

#[test]
fn fat_keeps_the_directory_whose_files_are_read_one_after_the_other() {
    for (format, unreadable) in [
        (Format::Fat12, usize::MAX),
        (Format::Fat16, usize::MAX),
        (Format::Fat32, usize::MAX),
        (Format::Fat32, 0),
    ] {
        let fixture = two_cluster_directory(format);
        let (disk, volume) = fixture.open_damaged(unreadable);
        for file in 0..20 {
            assert_eq!(volume.read_file(&format!("/A/{file}"), 9).unwrap(), [file]);
            if file == 1 {
                disk.reads.lock().clear();
            }
        }
        let reads = disk.reads.lock();
        for directory in [
            fixture.root_sector * 512,
            fixture.cluster_offset(341),
            fixture.cluster_offset(9),
        ] {
            assert!(!reads.contains(&(directory / 512)));
        }
    }
}

#[test]
fn fat_keeps_the_directory_whose_subdirectories_are_listed_one_after_the_other() {
    for format in [Format::Fat12, Format::Fat16, Format::Fat32] {
        let mut fixture = Fixture::new(format, 512);
        fixture.write_root(&records("", "A", 0x10, 10, 0));
        let mut listing = Vec::new();
        for directory in 20..36 {
            listing.extend(records("", &directory.to_string(), 0x10, directory, 0));
            fixture.set_link(directory.into(), 0xffffffff);
        }
        fixture.write(10, &listing);
        let (disk, volume) = fixture.open_damaged(usize::MAX);
        for directory in 20..36 {
            let nodes = volume.children_with_deleted_strict(&format!("/A/{directory}"));
            assert!(nodes.unwrap().is_empty());
            if directory == 21 {
                disk.reads.lock().clear();
            }
        }
        let reads = disk.reads.lock();
        for directory in [fixture.root_sector * 512, fixture.cluster_offset(10)] {
            assert!(!reads.contains(&(directory / 512)));
        }
    }
}

#[test]
fn fat_reads_report_the_unreadable_sectors_on_their_way_every_time() {
    let fixture = two_cluster_directory(Format::Fat16);
    let [first, second] = [341, 9].map(|cluster| fixture.cluster_offset(cluster) / 512);
    // Whether the files in the first and in the second cluster of the directory are
    // found, and whether looking for them reports the sector.
    for (format, unreadable, outcomes) in [
        // The primary boot sector, which every read needs.
        (Format::Fat32, 0, [(true, true), (true, true)]),
        // Half of the link between the clusters, the half that is zero.
        (Format::Fat12, 2, [(true, false), (true, true)]),
        // The whole link.
        (Format::Fat16, 2, [(true, false), (false, true)]),
        (Format::Fat16, second, [(true, false), (false, true)]),
        (Format::Fat16, first, [(false, true), (false, true)]),
    ] {
        let (_disk, volume) = two_cluster_directory(format).open_damaged(unreadable);
        let damaged = BadRegion {
            offset: unreadable as u64 * 512,
            len: 512,
        };
        for file in [3, 17, 4, 17, 18, 3] {
            *volume.layouts.lock() = FileLayouts::default();
            let path = format!("/A/{file}");
            let read = || volume.read_file(&path, 9);
            let (read, report) = volume.image.collect_read_faults(read);
            let (found, reported) = outcomes[usize::from(file > 15)];
            assert_eq!(read.ok(), found.then(|| vec![file]), "{path}");
            let expected = vec![damaged; usize::from(reported)];
            assert_eq!(report.bad_regions, expected, "{path}");
        }
    }
}

#[test]
fn fat_reports_unreadable_sectors_behind_another_case_only_for_the_listed_name() {
    for (name, expected) in [("X", 16), ("Y", 0)] {
        let mut fixture = two_cluster_directory(Format::Fat12);
        let mut lower_case = records("", "X", 0x20, 20, 1);
        lower_case[12] = 0x08;
        fixture.write(341, &lower_case);
        fixture.write(9, &records("", name, 0x20, 36, 1));
        // Half of the link between the clusters, the half that is zero.
        let (_disk, volume) = fixture.open_damaged(2);
        for _ in 0..3 {
            *volume.layouts.lock() = FileLayouts::default();
            let read = || volume.read_file("/A/X", 9);
            let (read, report) = volume.image.collect_read_faults(read);
            assert_eq!(read.unwrap(), [expected]);
            assert_eq!(report.read_faults_detected, expected == 16);
        }
    }
}

#[test]
fn fat_finds_files_up_to_where_the_chain_of_their_directory_breaks() {
    for next in [1, 341, 9000] {
        let mut fixture = two_cluster_directory(Format::Fat16);
        fixture.set_link(341, next);
        let (_temporary, volume) = fixture.open();
        for _ in 0..3 {
            *volume.layouts.lock() = FileLayouts::default();
            assert_eq!(volume.read_file("/A/3", 9).unwrap(), [3]);
            let error = volume.read_file("/A/17", 9).unwrap_err();
            assert_eq!(error.to_string(), "FAT entry /A/17: Corrupted file system");
        }
    }
}

#[test]
fn fat_rejects_cycles_short_chains_and_bad_cluster_numbers() {
    for next in [5, 0xffff, 0xfff7, 1, 9000] {
        let mut fixture = Fixture::new(Format::Fat16, 512);
        fixture.set_link(8, next);
        let (_temporary, volume) = fixture.open();
        assert!(volume.read_file("/PAYLOAD.BIN", 4096).is_err());
        assert!(volume.read_file_range("/PAYLOAD.BIN", 513, 1).is_err());
        assert!(volume.stream_file("/PAYLOAD.BIN", 512, |_| Ok(())).is_err());
    }
}

#[test]
fn fat12_reads_nonstandard_large_logical_sectors() {
    let fixture = Fixture::new(Format::Fat12, 8192);
    let (_temporary, volume) = fixture.open();
    assert_eq!(
        volume.read_file("/PAYLOAD.BIN", usize::MAX).unwrap(),
        vec![0x11; 1100]
    );
    assert_eq!(volume.volume_metadata().unwrap().cluster_size, 8192);
}

#[test]
fn fat_keeps_same_name_deleted_records_with_distinct_ids() {
    let mut fixture = Fixture::new(Format::Fat12, 512);
    let start = fixture.root_sector * 512;
    let mut short: [u8; 32] = fixture.bytes[start..start + 32].try_into().unwrap();
    short[0] = 0xe5;
    let mut long = [0u8; 32];
    long[0] = 0xe5;
    long[11] = 0x0f;
    let units: Vec<u16> = "PAYLOAD.BIN".encode_utf16().collect();
    for (index, offset) in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]
        .into_iter()
        .enumerate()
    {
        long[offset..offset + 2]
            .copy_from_slice(&units.get(index).copied().unwrap_or(0).to_le_bytes());
    }
    for (index, entry) in [long, short, long, short].into_iter().enumerate() {
        fixture.bytes[start + 32 + index * 32..start + 64 + index * 32].copy_from_slice(&entry);
    }
    let (_temporary, volume) = fixture.open();
    let nodes = volume.children_with_deleted("").unwrap();
    assert_eq!(
        nodes
            .iter()
            .map(|node| (node.name.as_str(), node.deleted))
            .collect::<Vec<_>>(),
        vec![
            ("PAYLOAD.BIN", false),
            ("PAYLOAD.BIN", true),
            ("PAYLOAD.BIN", true)
        ]
    );
    assert_ne!(nodes[1].id, nodes[2].id);
    // Both records start where the live file does, as renaming it leaves them.
    assert_eq!(
        deleted::parse_run_id(&nodes[1].id),
        Some(volume.file_stat("/PAYLOAD.BIN", "live").unwrap().data_runs)
    );
}

#[test]
fn fat_deleted_files_continue_behind_live_clusters() {
    let mut fixture = Fixture::new(Format::Fat32, 512);
    let record = fixture.root_sector * 512 + 32;
    let record = &mut fixture.bytes[record..record + 32];
    record[..11].copy_from_slice(b"\xe5IDEO   MP4");
    record[11] = 0x20;
    record[26..28].copy_from_slice(&3u16.to_le_bytes());
    record[28..32].copy_from_slice(&1100u32.to_le_bytes());
    // Clusters 5, 6 and 8 belong to PAYLOAD.BIN. Cluster 65539 has the same low
    // half as 3 and nothing but free space behind it.
    let mut content = vec![0xaa; 1100];
    content[..12].copy_from_slice(b"\0\0\0\x20ftypisom");
    for (cluster, piece) in [3, 4, 7].into_iter().zip(content.chunks(512)) {
        let offset = fixture.cluster_offset(cluster);
        fixture.bytes[offset..offset + piece.len()].copy_from_slice(piece);
    }
    let (temporary, volume) = fixture.open();
    let nodes = volume.children_with_deleted("").unwrap();
    assert_eq!((nodes[1].name.as_str(), nodes[1].size), ("_IDEO.MP4", 1100));
    let image = Arc::new(EvidenceSession::open(temporary.path()).unwrap());
    assert_eq!(read_file(&image, &nodes[1].id).unwrap(), content);
}

#[test]
fn fat_deleted_metadata_uses_absolute_fixed_root_offsets() {
    for format in [Format::Fat12, Format::Fat16] {
        for sector_size in [512, 8192] {
            let mut fixture = Fixture::new(format, sector_size);
            let root_offset = fixture.root_sector * sector_size;
            let mut entry: [u8; 32] = fixture.bytes[root_offset..root_offset + 32]
                .try_into()
                .unwrap();
            entry[0] = 0xe5;
            fixture.bytes[root_offset + 32..root_offset + 64].copy_from_slice(&entry);
            // A zero-length deleted directory still has a metadata address.
            entry[11] = 0x10;
            entry[26..32].fill(0);
            fixture.bytes[root_offset + 64..root_offset + 96].copy_from_slice(&entry);
            let base_offset = 4 * 512;
            let (temporary, volume) = fixture.open_at(base_offset);
            let nodes = volume.children_with_deleted("").unwrap();
            assert_eq!(
                nodes
                    .iter()
                    .map(|node| (node.deleted, node.inode))
                    .collect::<Vec<_>>(),
                vec![
                    (false, Some((base_offset + root_offset) as u64)),
                    (true, Some((base_offset + root_offset + 32) as u64)),
                    (true, Some((base_offset + root_offset + 64) as u64)),
                ]
            );
            let root_id = hex::encode("part:0");
            assert_eq!(nodes[2].id, format!("deleted:fat:part:0:{root_id}:64"));
            assert_eq!(
                std::fs::read(temporary.path()).unwrap(),
                [vec![0; base_offset], fixture.bytes].concat()
            );
        }
    }
}

#[test]
fn fat_deleted_metadata_follows_fragmented_directory_clusters() {
    for format in [Format::Fat12, Format::Fat16, Format::Fat32] {
        let mut fixture = Fixture::new(format, 512);
        let root_offset = fixture.root_sector * 512;
        let mut entry: [u8; 32] = fixture.bytes[root_offset..root_offset + 32]
            .try_into()
            .unwrap();
        // The directory traverses a later physical cluster before an earlier one.
        fixture.set_link(9, 3);
        fixture.set_link(3, 0xffffffff);
        let path = if matches!(format, Format::Fat32) {
            fixture.set_link(2, 9);
            ""
        } else {
            let mut directory = [0u8; 32];
            directory[..11].copy_from_slice(b"FOLDER     ");
            directory[11] = 0x10;
            directory[26..28].copy_from_slice(&9u16.to_le_bytes());
            fixture.bytes[root_offset + 32..root_offset + 64].copy_from_slice(&directory);
            "/FOLDER"
        };
        entry[0] = 0xe5;
        let first_offset = fixture.cluster_offset(9) + 32;
        let second_offset = fixture.cluster_offset(3) + 64;
        fixture.bytes[first_offset..first_offset + 32].copy_from_slice(&entry);
        fixture.bytes[second_offset..second_offset + 32].copy_from_slice(&entry);
        let base_offset = 4 * 512;
        let (_temporary, volume) = fixture.open_at(base_offset);
        let nodes: Vec<_> = volume
            .children_with_deleted(path)
            .unwrap()
            .into_iter()
            .filter(|node| node.deleted)
            .collect();
        assert_eq!(
            nodes
                .iter()
                .map(|node| (node.name.as_str(), node.inode))
                .collect::<Vec<_>>(),
            vec![
                ("_AYLOAD.BIN", Some((base_offset + first_offset) as u64)),
                ("_AYLOAD.BIN", Some((base_offset + second_offset) as u64)),
            ]
        );
        let preceding_bytes = if matches!(format, Format::Fat32) {
            512
        } else {
            0
        };
        let parent_id = hex::encode(volume.node_id(path));
        let ranges = [(5, 0x200), (8, 0x200), (6, 0x4c)]
            .map(|(cluster, length)| {
                let offset = base_offset + fixture.cluster_offset(cluster);
                format!(":{offset:#x}:{length:#x}")
            })
            .concat();
        assert_eq!(
            nodes.iter().map(|node| node.id.clone()).collect::<Vec<_>>(),
            [preceding_bytes + 32, preceding_bytes + 512 + 64].map(|slot_offset| {
                format!("deleted:run:part:0:fat:{parent_id}:{slot_offset}{ranges}")
            })
        );
    }
}
