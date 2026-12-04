//! Scans and directory listings read many file records at once.
use super::*;

const RECORDS: usize = 32;

/// Turns the file record `number` into a directory with these index entries:
/// file record, sequence number and name.
fn directory(image: &mut [u8], number: usize, entries: &[(u64, u16, &str)]) {
    let mut index = Vec::new();
    for &(record, sequence, name) in entries {
        let attribute = filename(name, 1);
        let key = &attribute[24..24 + 66 + name.len() * 2];
        let size = (16 + key.len()).next_multiple_of(8);
        let mut entry = vec![0; size];
        entry[..8].copy_from_slice(&(record | (u64::from(sequence) << 48)).to_le_bytes());
        entry[8..10].copy_from_slice(&(size as u16).to_le_bytes());
        entry[10..12].copy_from_slice(&(key.len() as u16).to_le_bytes());
        entry[16..16 + key.len()].copy_from_slice(key);
        index.extend(entry);
    }
    let mut end = [0; 16];
    end[8] = 16;
    end[12] = 2;
    index.extend(end);
    let mut root = vec![0; 32];
    root[..4].copy_from_slice(&0x30u32.to_le_bytes());
    root[4] = 1;
    root[8..12].copy_from_slice(&4096u32.to_le_bytes());
    root[12] = 1;
    root[16] = 16;
    let length = (16 + index.len()) as u32;
    root[20..24].copy_from_slice(&length.to_le_bytes());
    root[24..28].copy_from_slice(&length.to_le_bytes());
    root.extend(index);
    record(image, number, &[named_resident(0x90, "$I30", &root)]);
    image[MFT + number * 1024 + 22] = 3;
}

/// Opens `image` as a disk whose sector `missing` cannot be read.
fn open_damaged(image: &[u8], missing: usize) -> (tempfile::TempDir, DiskImage) {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("disk.bin"), image).unwrap();
    std::fs::write(directory.path().join("missing.bin"), []).unwrap();
    let behind = missing + 1;
    let descriptor = format!(
        "# Disk DescriptorFile\ncreateType=\"monolithicFlat\"\n\
         RW {missing} FLAT \"disk.bin\" 0\nRW 1 FLAT \"missing.bin\" 0\n\
         RW {} FLAT \"disk.bin\" {behind}\n",
        image.len() / 512 - behind
    );
    let path = directory.path().join("disk.vmdk");
    std::fs::write(&path, descriptor).unwrap();
    let image = DiskImage::open(&path).unwrap();
    (directory, image)
}

fn names(nodes: &[FsNode]) -> Vec<&str> {
    nodes.iter().map(|node| node.name.as_str()).collect()
}

#[test]
fn a_listing_keeps_the_entries_whose_records_are_still_theirs() {
    let mut bytes = image();
    directory(
        &mut bytes,
        16,
        &[
            (30, 1, "b"),
            (17, 1, "C"),
            (17, 2, "stale"),
            (18, 0, "a"),
            (18, 0, "a"),
            (29, 1, "unused"),
            (400, 1, "beyond"),
            (20, 1, "folder"),
        ],
    );
    directory(&mut bytes, 20, &[]);
    for (number, length) in [(17, 3), (18, 5), (30, 7)] {
        record(&mut bytes, number, &[resident(0x80, &vec![0; length])]);
    }
    let (_file, image) = open_image(&bytes);
    let volume = NtfsVolume::open(&image, &image.partitions[0]).unwrap();
    let listed: Vec<_> = volume
        .children(16)
        .unwrap()
        .into_iter()
        .map(|node| (node.name, node.inode, node.size))
        .collect();
    assert_eq!(
        listed,
        [
            ("a".to_string(), Some(18), 5),
            ("b".to_string(), Some(30), 7),
            ("C".to_string(), Some(17), 3),
            ("folder".to_string(), Some(20), 0),
        ]
    );
}

#[test]
fn an_unreadable_record_concerns_only_the_listings_that_name_it() {
    let mut bytes = image();
    directory(
        &mut bytes,
        16,
        &[(18, 1, "a"), (19, 1, "b"), (21, 1, "c"), (22, 1, "d")],
    );
    directory(
        &mut bytes,
        17,
        &[(19, 1, "b"), (20, 1, "lost"), (21, 1, "c")],
    );
    for number in 18..23 {
        record(&mut bytes, number, &[filename("name", 1)]);
    }
    let sector = (MFT + 20 * 1024) / 512;
    let (_directory, image) = open_damaged(&bytes, sector);
    let volume = NtfsVolume::open(&image, &image.partitions[0]).unwrap();
    for _ in 0..2 {
        let (children, faults) = image.collect_read_faults(|| volume.children(16));
        assert_eq!(names(&children.unwrap()), ["a", "b", "c", "d"]);
        assert!(!faults.read_faults_detected, "{faults:?}");
        let (children, faults) = image.collect_read_faults(|| volume.children(17));
        assert_eq!(names(&children.unwrap()), ["b", "c"]);
        assert_eq!(faults.synthetic_bytes, 512);
        assert_eq!(faults.bad_regions[0].offset, sector as u64 * 512);
    }
}

#[test]
fn a_scan_reports_what_its_threads_could_not_read() {
    let mut bytes = image();
    for number in 16..RECORDS {
        record(&mut bytes, number, &[filename(&format!("{number}"), 1)]);
        // The odd ones are deleted.
        bytes[MFT + number * 1024 + 22] = 1 - (number % 2) as u8;
    }
    let sector = (MFT + 21 * 1024) / 512;
    let (_directory, image) = open_damaged(&bytes, sector);
    let volume = NtfsVolume::open(&image, &image.partitions[0]).unwrap();
    let cancel = CancellationToken::new();
    let (scanned, faults) =
        image.collect_read_faults(|| volume.scan_tree_edges(usize::MAX, &cancel, &mut |_| {}));
    let found: Vec<_> = scanned
        .unwrap()
        .0
        .iter()
        .map(|edge| edge.record_number)
        .collect();
    assert_eq!(found, [(16..21), (22..32)].map(Vec::from_iter).concat());
    assert_eq!(faults.synthetic_bytes, 512);
    assert_eq!(faults.bad_regions[0].offset, sector as u64 * 512);

    let (deleted, faults) = image.collect_read_faults(|| volume.build_deleted_snapshot());
    let found: Vec<_> = deleted
        .unwrap()
        .entries
        .iter()
        .map(|entry| entry.record_number)
        .collect();
    assert_eq!(found, [17, 19, 23, 25, 27, 29, 31]);
    assert_eq!(faults.synthetic_bytes, 512);
}

#[test]
fn a_scan_stops_after_the_record_that_reaches_its_limit() {
    let mut bytes = image();
    for number in 16..RECORDS {
        let mut attributes: Vec<_> = (0..1 + number % 3)
            .map(|link| filename(&format!("{number}.{link}"), 1))
            .collect();
        if number % 4 == 0 {
            attributes.push(named_resident(0x80, "extra", b"stream"));
        }
        record(&mut bytes, number, &attributes);
    }
    let (_file, image) = open_image(&bytes);
    let volume = NtfsVolume::open(&image, &image.partitions[0]).unwrap();
    let mut fs = volume.reader();
    let (mut edges, mut streams) = (Vec::new(), Vec::new());
    for number in 0..RECORDS as u64 {
        if let Ok(file) = volume.ntfs.file(&mut fs, number) {
            volume.collect_record_edges(&mut fs, &file, &mut edges, &mut streams);
        }
    }
    assert_eq!((edges.len(), streams.len()), (32, 4));

    let cancel = CancellationToken::new();
    for limit in 0..edges.len() + 2 {
        let mut progress = Vec::new();
        let (found, extra, truncated) = volume
            .scan_tree_edges(limit, &cancel, &mut |done| progress.push(done))
            .unwrap();
        // One past the last record that is kept.
        let end = match limit {
            0 => 0,
            _ => edges
                .get(limit - 1)
                .map_or(RECORDS as u64, |edge| edge.record_number + 1),
        };
        let kept = edges.partition_point(|edge| edge.record_number < end);
        assert_eq!(found, edges[..kept], "limit {limit}");
        assert_eq!(truncated, end < RECORDS as u64, "limit {limit}");
        let expected = streams.iter().filter(|stream| stream.record_number < end);
        assert!(extra
            .iter()
            .map(|stream| (stream.record_number, &stream.name, stream.size))
            .eq(expected.map(|stream| (stream.record_number, &stream.name, stream.size))));
        assert_eq!(progress.last(), Some(&(kept as u64)));
    }
    cancel.cancel();
    assert!(volume
        .scan_tree_edges(usize::MAX, &cancel, &mut |_| {})
        .is_err());
}
