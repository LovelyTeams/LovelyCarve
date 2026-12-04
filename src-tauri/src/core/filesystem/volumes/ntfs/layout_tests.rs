//! Mapped streams read like the ones whose run list is followed.
use super::*;

/// `length` bytes of the file at 16, read by jumping through it in one open.
fn read_in_place(volume: &NtfsVolume<'_>, reads: &[(u64, usize)]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    volume
        .with_range_reader(16, &mut |read_at| {
            for &(offset, length) in reads {
                // The buffer still holds other bytes.
                let mut buffer = vec![0xA5; length];
                let read = read_at(offset, &mut buffer)?;
                buffer.truncate(read);
                out.push(buffer);
            }
            Ok(())
        })
        .unwrap();
    out
}

/// Checks reads all over `expected`, the content of the file at 16, through a
/// freshly opened volume, one that has the file mapped, and one open file.
fn assert_ranges(image: &DiskImage, expected: &[u8]) {
    let size = expected.len();
    let mut reads: Vec<(u64, usize)> = vec![
        (0, size),
        (0, size + 9),
        (size as u64, 1),
        (u64::MAX, 4),
        (size as u64 - 1, 10),
    ];
    for start in (0..size).step_by(1501) {
        reads.extend([(start as u64, 1), (start as u64, 700), (start as u64, 9000)]);
    }
    let expected_at = |offset: u64, length: usize| {
        let start = usize::try_from(offset).unwrap_or(size).min(size);
        &expected[start..start.saturating_add(length).min(size)]
    };
    let mapped = NtfsVolume::open(image, &image.partitions[0]).unwrap();
    for &(offset, length) in &reads {
        let fresh = NtfsVolume::open(image, &image.partitions[0]).unwrap();
        for volume in [&fresh, &mapped, &mapped] {
            assert_eq!(
                volume.read_range(16, offset, length).unwrap(),
                expected_at(offset, length),
                "{length} bytes at {offset}"
            );
        }
    }
    assert!(mapped.layout(16, "").is_some());
    let volume = NtfsVolume::open(image, &image.partitions[0]).unwrap();
    for (read, &(offset, length)) in read_in_place(&volume, &reads).iter().zip(&reads) {
        assert_eq!(read, expected_at(offset, length), "{length} at {offset}");
    }
}

#[test]
fn fragments_holes_and_unwritten_tails_read_alike_from_a_map() {
    let mut bytes = image();
    // Two clusters, a hole of two, one cluster further on, the two next to
    // it as a run of their own, then one whose end was never written.
    let runs = [
        0x11, 2, 40, 0x01, 2, 0x11, 1, 10, 0x11, 2, 1, 0x11, 1, 0xF0, 0,
    ];
    let clusters = 8;
    let length = clusters * CLUSTER - 100;
    let initialized = length - 3000;
    let mut attribute = non_resident(
        "",
        &runs,
        length as u64,
        initialized as u64,
        (clusters * CLUSTER) as u64,
    );
    attribute[12..14].copy_from_slice(&0x8000u16.to_le_bytes());
    attribute[34] = 0;
    record(&mut bytes, 16, &[attribute]);
    let mut expected = Vec::new();
    for cluster in [
        Some(40),
        Some(41),
        None,
        None,
        Some(50),
        Some(51),
        Some(52),
        Some(35),
    ] {
        let content: Vec<u8> = (0..CLUSTER)
            .map(|index| match cluster {
                Some(cluster) => (index * 7 + cluster) as u8 | 1,
                None => 0,
            })
            .collect();
        if let Some(cluster) = cluster {
            bytes[cluster * CLUSTER..(cluster + 1) * CLUSTER].copy_from_slice(&content);
        }
        expected.extend(content);
    }
    expected.truncate(length);
    expected[initialized..].fill(0);
    let (_file, image) = open_image(&bytes);
    assert_ranges(&image, &expected);
}

#[test]
fn a_run_list_spread_over_records_is_mapped_whole() {
    let mut bytes = image();
    let mut entries = Vec::new();
    for (number, vcn) in [(16u64, 0u64), (17, 1), (18, 3)] {
        let mut entry = vec![0; 32];
        entry[..4].copy_from_slice(&0x80u32.to_le_bytes());
        entry[4..6].copy_from_slice(&32u16.to_le_bytes());
        entry[8..16].copy_from_slice(&vcn.to_le_bytes());
        entry[16..24].copy_from_slice(&(number | (1 << 48)).to_le_bytes());
        entries.extend(entry);
    }
    let mut list = resident(0x20, &entries);
    list[14..16].copy_from_slice(&1u16.to_le_bytes());
    let length = 5 * CLUSTER - 7;
    let mut expected = Vec::new();
    for (index, (runs, vcn, clusters)) in [
        (vec![0x11, 1, 40, 0], 0u64, vec![40]),
        (vec![0x11, 1, 60, 0x11, 1, 0xF0, 0], 1, vec![60, 44]),
        (vec![0x11, 2, 70, 0], 3, vec![70, 71]),
    ]
    .into_iter()
    .enumerate()
    {
        let size = if index == 0 { length as u64 } else { 0 };
        let mut piece = non_resident("", &runs, size, size, 5 * CLUSTER as u64);
        piece[12..14].fill(0);
        piece[34] = 0;
        piece[16..24].copy_from_slice(&vcn.to_le_bytes());
        piece[24..32].copy_from_slice(&(vcn + clusters.len() as u64 - 1).to_le_bytes());
        for cluster in clusters {
            bytes[cluster * CLUSTER..(cluster + 1) * CLUSTER].fill(cluster as u8);
            expected.extend(vec![cluster as u8; CLUSTER]);
        }
        if index == 0 {
            record(&mut bytes, 16, &[list.clone(), piece]);
        } else {
            record(&mut bytes, 16 + index, &[piece]);
        }
    }
    expected.truncate(length);
    let (_file, image) = open_image(&bytes);
    assert_ranges(&image, &expected);
}

#[test]
fn streams_without_a_map_keep_their_reader() {
    let mut bytes = image();
    let mut compressed = non_resident("", &[0x11, 1, 32, 0x01, 15, 0], 6000, 6000, UNIT as u64);
    compressed[24..32].copy_from_slice(&15u64.to_le_bytes());
    record(&mut bytes, 16, &[compressed]);
    let stored = repeated_unit(b'A');
    bytes[32 * CLUSTER..32 * CLUSTER + stored.len()].copy_from_slice(&stored);
    record(&mut bytes, 17, &[resident(0x80, b"held in the record")]);
    // The first cluster is fine, the rest of the run list is not.
    let mut damaged = non_resident("", &[0x11, 1, 33, 0xf1, 1, 0], 8192, 8192, 8192);
    damaged[12..14].fill(0);
    damaged[34] = 0;
    record(&mut bytes, 18, &[damaged]);
    bytes[33 * CLUSTER..34 * CLUSTER].fill(b'D');
    let (_file, image) = open_image(&bytes);
    let volume = NtfsVolume::open(&image, &image.partitions[0]).unwrap();
    for _ in 0..3 {
        assert_eq!(volume.read_range(16, 4090, 20).unwrap(), vec![b'A'; 20]);
        assert_eq!(volume.read_range(17, 5, 2).unwrap(), b"in");
        assert_eq!(volume.read_range(18, 100, 50).unwrap(), vec![b'D'; 50]);
        assert!(volume.read_range(18, 4090, 20).is_err());
        assert!(volume.read_range(5, 0, 1).is_err());
        assert!(volume.read_data_stream_range(16, "absent", 0, 1).is_err());
    }
    for record in [16, 17, 18] {
        assert!(volume.layout(record, "").is_none(), "{record}");
    }
}
