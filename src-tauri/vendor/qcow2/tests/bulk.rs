//! Reads spanning many clusters of every kind, against bytes built alongside a
//! synthetic QCOW 3 image: contiguous and scattered data clusters, compressed
//! clusters packed byte to byte, zero clusters, unallocated clusters with and
//! without a backing file, and an L2 table that is absent.
use positioned_io::{ReadAt, Size};
use qcow2::Qcow2;
use std::io::{self, Write};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

const CLUSTER_BITS: u32 = 12;
const CLUSTER: usize = 1 << CLUSTER_BITS;
const L2_ENTRIES: usize = CLUSTER / 8;
const GUEST_CLUSTERS: usize = 2048;
const TABLES: usize = GUEST_CLUSTERS / L2_ENTRIES;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Contiguous,
    Scattered,
    Compressed,
    Zero,
    Unallocated,
}

/// What guest cluster `index` holds. The last L2 table is never written.
fn kind(index: usize) -> Kind {
    match index {
        0..=299 | 1100..=1535 => Kind::Contiguous,
        300..=399 => Kind::Scattered,
        400..=699 => Kind::Compressed,
        700..=799 => Kind::Zero,
        900..=1099 if index.is_multiple_of(2) => Kind::Compressed,
        900..=1099 => Kind::Contiguous,
        _ => Kind::Unallocated,
    }
}

/// Guest bytes of a data cluster: compressible stretches and noise.
fn cluster_bytes(index: usize) -> Vec<u8> {
    let mut state = (index as u32).wrapping_mul(2_654_435_761) | 1;
    (0..CLUSTER)
        .map(|offset| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            if (offset / 300) % 2 == 0 {
                (index + offset / 64) as u8
            } else {
                state as u8
            }
        })
        .collect()
}

fn deflate(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn put32(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn put64(image: &mut [u8], offset: usize, value: u64) {
    image[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

struct Fixture {
    image: Vec<u8>,
    /// Guest bytes; unallocated clusters read as zeroes here.
    guest: Vec<u8>,
    /// Host offsets of the compressed clusters, by guest cluster.
    compressed_at: Vec<(usize, u64)>,
}

/// A QCOW 3 image of 8 MiB with 4 KiB clusters: header, L1, three L2 tables,
/// the data clusters, then the compressed clusters packed back to back.
fn fixture(backing_name: Option<&str>) -> Fixture {
    let l1_at = CLUSTER;
    let l2_at = 2 * CLUSTER;
    let data_at = (2 + TABLES) * CLUSTER;
    let data_clusters = (0..GUEST_CLUSTERS)
        .filter(|index| matches!(kind(*index), Kind::Contiguous | Kind::Scattered))
        .count();
    let mut image = vec![0u8; data_at + data_clusters * CLUSTER];
    put32(&mut image, 0, 0x5146_49fb);
    put32(&mut image, 4, 3);
    put32(&mut image, 20, CLUSTER_BITS);
    put64(&mut image, 24, (GUEST_CLUSTERS * CLUSTER) as u64);
    put32(&mut image, 36, TABLES as u32);
    put64(&mut image, 40, l1_at as u64);
    put32(&mut image, 96, 4);
    put32(&mut image, 100, 104);
    if let Some(name) = backing_name {
        put64(&mut image, 8, 512);
        put32(&mut image, 16, name.len() as u32);
        image[512..512 + name.len()].copy_from_slice(name.as_bytes());
    }
    // The last L2 table stays absent.
    for table in 0..TABLES - 1 {
        put64(
            &mut image,
            l1_at + table * 8,
            (1 << 63) | (l2_at + table * CLUSTER) as u64,
        );
    }

    let mut guest = vec![0u8; GUEST_CLUSTERS * CLUSTER];
    let mut next_data = data_at;
    let scattered: Vec<usize> = (300..400).rev().collect();
    let mut compressed = Vec::new();
    for index in 0..GUEST_CLUSTERS {
        let entry_at = l2_at + index * 8;
        match kind(index) {
            Kind::Contiguous => {
                let bytes = cluster_bytes(index);
                image[next_data..next_data + CLUSTER].copy_from_slice(&bytes);
                guest[index * CLUSTER..(index + 1) * CLUSTER].copy_from_slice(&bytes);
                put64(&mut image, entry_at, (1 << 63) | next_data as u64);
                next_data += CLUSTER;
            }
            // Laid out in reverse order, one host cluster apart from the next guest cluster.
            Kind::Scattered if index == 300 => {
                for guest_index in scattered.iter().copied() {
                    let bytes = cluster_bytes(guest_index);
                    image[next_data..next_data + CLUSTER].copy_from_slice(&bytes);
                    guest[guest_index * CLUSTER..(guest_index + 1) * CLUSTER]
                        .copy_from_slice(&bytes);
                    put64(
                        &mut image,
                        l2_at + guest_index * 8,
                        (1 << 63) | next_data as u64,
                    );
                    next_data += CLUSTER;
                }
            }
            Kind::Scattered => {}
            Kind::Compressed => {
                let bytes = cluster_bytes(index);
                guest[index * CLUSTER..(index + 1) * CLUSTER].copy_from_slice(&bytes);
                compressed.push((index, deflate(&bytes)));
            }
            Kind::Zero => put64(&mut image, entry_at, 1),
            Kind::Unallocated => {}
        }
    }
    // Compressed streams follow one another byte for byte, as QEMU writes them.
    let mut compressed_at = Vec::new();
    for (index, stream) in compressed {
        let position = image.len() as u64;
        image.extend_from_slice(&stream);
        let sectors = (position % 512 + stream.len() as u64).div_ceil(512) - 1;
        let shift = 70 - CLUSTER_BITS;
        put64(
            &mut image,
            l2_at + index * 8,
            (1 << 62) | (sectors << shift) | position,
        );
        compressed_at.push((index, position));
    }
    Fixture {
        image,
        guest,
        compressed_at,
    }
}

fn read(qcow: &Qcow2<impl ReadAt + Sync>, position: usize, length: usize) -> Vec<u8> {
    let mut bytes = vec![0xA5; length];
    let count = qcow.read_at(position as u64, &mut bytes).unwrap();
    bytes.truncate(count);
    bytes
}

#[test]
fn reads_of_every_shape_match_the_guest_bytes() {
    let fixture = fixture(None);
    let qcow = Qcow2::open(fixture.image).unwrap();
    let guest = &fixture.guest;
    assert_eq!(read(&qcow, 0, guest.len() + 99), *guest);
    let mut positions = vec![1, 4095, 4096, 4097, guest.len() - 1];
    for boundary in [300, 400, 700, 800, 900, 1100, 1536] {
        positions.extend([
            boundary * CLUSTER - 1,
            boundary * CLUSTER,
            boundary * CLUSTER + 7,
        ]);
    }
    for position in positions {
        for length in [1, 511, 4096, 4097, 3 * CLUSTER + 5, 1 << 20, 3 << 20] {
            let end = (position + length).min(guest.len());
            assert_eq!(
                read(&qcow, position, length),
                &guest[position..end],
                "position {position} length {length}"
            );
        }
    }
}

#[test]
fn many_threads_read_the_same_bytes() {
    let fixture = fixture(None);
    let qcow = Qcow2::open(fixture.image).unwrap();
    let guest = &fixture.guest;
    std::thread::scope(|scope| {
        for worker in 0..8usize {
            let qcow = &qcow;
            scope.spawn(move || {
                for step in 0..40usize {
                    let position = (worker * 7919 + step * 104_729) * 37 % guest.len();
                    let length = [4096, 65_536, 300_000, 2_500_000][step % 4];
                    let end = (position + length).min(guest.len());
                    assert_eq!(read(qcow, position, length), &guest[position..end]);
                }
            });
        }
    });
}

/// A RAW backing file 3000 bytes shorter than the guest.
fn backing_bytes() -> Vec<u8> {
    (0..GUEST_CLUSTERS * CLUSTER - 3000)
        .map(|offset| (offset % 241) as u8)
        .collect()
}

/// The guest bytes of `fixture` over `backing`.
fn with_backing(fixture: &Fixture, backing: &[u8]) -> Vec<u8> {
    let mut expected = fixture.guest.clone();
    for index in (0..GUEST_CLUSTERS).filter(|index| kind(*index) == Kind::Unallocated) {
        let start = index * CLUSTER;
        let end = ((index + 1) * CLUSTER).min(backing.len());
        if start < end {
            expected[start..end].copy_from_slice(&backing[start..end]);
        }
    }
    expected
}

#[test]
fn unallocated_clusters_read_the_backing_file_and_zero_clusters_do_not() {
    let fixture = fixture(Some("base.raw"));
    let backing = backing_bytes();
    let expected = with_backing(&fixture, &backing);
    let mut qcow = Qcow2::open(fixture.image).unwrap();
    qcow.set_backing(Arc::new(backing)).unwrap();
    assert_eq!(read(&qcow, 0, expected.len()), expected);
    assert_eq!(
        read(&qcow, 750 * CLUSTER, CLUSTER),
        vec![0; CLUSTER],
        "zero cluster"
    );
}

#[test]
fn an_image_opened_by_path_serves_many_threads_with_its_backing_file() {
    let fixture = fixture(Some("base.raw"));
    let backing = backing_bytes();
    let expected = with_backing(&fixture, &backing);
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("base.raw"), &backing).unwrap();
    std::fs::write(directory.path().join("top.qcow2"), &fixture.image).unwrap();
    let qcow = Qcow2::open_path(directory.path().join("top.qcow2")).unwrap();
    // More threads than an image file opens handles, so some reads wait.
    std::thread::scope(|scope| {
        for worker in 0..24usize {
            let (qcow, expected) = (&qcow, &expected);
            scope.spawn(move || {
                for step in 0..60usize {
                    let position = (worker * 7919 + step * 104_729) * 37 % expected.len();
                    let length = [4096, 65_536, 300_000, 2_500_000][step % 4];
                    let end = (position + length).min(expected.len());
                    assert_eq!(read(qcow, position, length), &expected[position..end]);
                }
            });
        }
    });
}

/// A source whose positioned reads are counted.
struct Counted {
    bytes: Vec<u8>,
    reads: Arc<AtomicUsize>,
}

impl ReadAt for Counted {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes.read_at(position, buffer)
    }
}

impl Size for Counted {
    fn size(&self) -> io::Result<Option<u64>> {
        self.bytes.size()
    }
}

/// The image over a counted source, and the reads it made while opening.
fn counted(image: Vec<u8>) -> (Qcow2<Counted>, Arc<AtomicUsize>, usize) {
    let reads = Arc::new(AtomicUsize::new(0));
    let qcow = Qcow2::open(Counted {
        bytes: image,
        reads: Arc::clone(&reads),
    })
    .unwrap();
    let opened = reads.load(Ordering::Relaxed);
    (qcow, reads, opened)
}

#[test]
fn sequential_reads_fetch_tables_and_runs_in_few_reads() {
    let fixture = fixture(None);
    let guest = &fixture.guest;
    let (qcow, reads, opened) = counted(fixture.image.clone());
    // 1536 allocated guest clusters in 1 MiB pieces: one read per L2 table, per
    // run of data clusters stored in guest order and per run of packed
    // compressed clusters, besides 200 data clusters with no stored neighbour.
    for position in (0..guest.len()).step_by(1 << 20) {
        assert_eq!(
            read(&qcow, position, 1 << 20),
            &guest[position..position + (1 << 20)]
        );
    }
    let used = reads.load(Ordering::Relaxed) - opened;
    assert!(used < 400, "{used} source reads");

    // Small reads in one L2 table read the table once.
    let (qcow, reads, opened) = counted(fixture.image);
    for position in (0..64).map(|index| index * CLUSTER + 100) {
        assert_eq!(read(&qcow, position, 50), &guest[position..position + 50]);
    }
    assert_eq!(reads.load(Ordering::Relaxed) - opened, 64 + 1);
}

#[test]
fn a_corrupt_compressed_cluster_fails_whole_and_partial_reads() {
    let mut fixture = fixture(None);
    let (index, position) = fixture.compressed_at[10];
    // A final block of the reserved type 3.
    fixture.image[position as usize] = 0xFF;
    let qcow = Qcow2::open(fixture.image).unwrap();
    let mut bytes = vec![0; 4 << 20];
    assert!(qcow.read_at(0, &mut bytes).is_err());
    let mut part = vec![0; 100];
    assert!(qcow
        .read_at((index * CLUSTER + 7) as u64, &mut part)
        .is_err());
    let next = (index + 1) * CLUSTER;
    assert_eq!(
        read(&qcow, next, CLUSTER),
        &fixture.guest[next..next + CLUSTER]
    );
}
