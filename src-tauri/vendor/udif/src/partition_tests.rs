//! Tests for on-demand partition reads.

use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::format::MishHeader;
use crate::writer::{CompressionMethod, DmgWriter};

/// Deterministic bytes that compress somewhat: runs of a counter mixed with noise.
fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761).max(1);
    (0..len)
        .map(|index| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            if (index / 700) % 3 == 0 {
                (index / 7) as u8
            } else {
                state as u8
            }
        })
        .collect()
}

/// Partition data with compressible, random and all-zero chunks and a tail
/// that is not a whole sector.
fn partition_data(len: usize) -> Vec<u8> {
    let mut data = pattern(len, 7);
    let zero_from = len / 3;
    data[zero_from..zero_from + 20_000].fill(0);
    data
}

fn build_dmg(
    method: CompressionMethod,
    chunk_size: usize,
    partitions: &[(&str, &[u8])],
) -> Vec<u8> {
    let mut dmg = Vec::new();
    let mut writer = DmgWriter::new(Cursor::new(&mut dmg))
        .compression(method)
        .chunk_size(chunk_size);
    for (name, data) in partitions {
        writer.add_partition(name, data).unwrap();
    }
    writer.finish().unwrap();
    dmg
}

/// The partition as the full extraction produces it.
fn extracted(dmg: &[u8]) -> Vec<u8> {
    let mut reader = DmgReader::new(Cursor::new(dmg)).unwrap();
    let id = reader.main_partition_id().unwrap();
    let mut output = Vec::new();
    reader.decompress_partition_to(id, &mut output).unwrap();
    output
}

fn read<S: ReadAt + Sync>(reader: &PartitionReader<S>, offset: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0xA5; len];
    let read = reader.read_at(offset, &mut buf).unwrap();
    buf.truncate(read);
    buf
}

/// Compare reads of many shapes with the matching slice of `expected`.
fn check_read_shapes<S: ReadAt + Sync>(reader: &PartitionReader<S>, expected: &[u8], run: usize) {
    let len = expected.len();
    assert_eq!(reader.len(), len as u64);
    assert_eq!(read(reader, 0, len + 100), expected);
    let mut offsets = vec![0, 1, 511, 512, 513, len / 2, len - 1, len];
    for boundary in (run..len).step_by(run).take(6) {
        offsets.extend([boundary - 1, boundary, boundary + 1]);
    }
    for offset in offsets {
        for size in [1, 511, 512, 513, run - 1, run, run + 1, 3 * run + 7] {
            let end = (offset + size).min(len);
            assert_eq!(
                read(reader, offset as u64, size),
                &expected[offset.min(len)..end],
                "offset {offset} size {size}"
            );
        }
    }
    assert!(read(reader, len as u64 + 1, 10).is_empty());
}

#[test]
fn reads_match_the_extracted_partition_for_every_codec() {
    let data = partition_data(150_000);
    for method in [
        CompressionMethod::Raw,
        CompressionMethod::Zlib,
        CompressionMethod::Bzip2,
        CompressionMethod::Lzfse,
    ] {
        let dmg = build_dmg(method, 8192, &[("disk image (Apple_HFS : 1)", &data)]);
        let expected = extracted(&dmg);
        assert_eq!(&expected[..data.len()], &data[..], "{method:?}");
        let reader = PartitionReader::open_main(dmg).unwrap();
        check_read_shapes(&reader, &expected, 8192);
    }
}

#[test]
fn large_reads_decode_whole_runs_and_match_from_many_threads() {
    let data = partition_data(5 * 1024 * 1024 + 300);
    let dmg = build_dmg(CompressionMethod::Zlib, 64 * 1024, &[("Apple_APFS", &data)]);
    let expected = extracted(&dmg);
    let reader = PartitionReader::open_main(dmg).unwrap();
    // One read over every run, and windows that start and end inside runs.
    assert_eq!(read(&reader, 0, expected.len()), expected);
    assert_eq!(
        read(&reader, 1000, 3 * 1024 * 1024),
        &expected[1000..1000 + 3 * 1024 * 1024]
    );
    std::thread::scope(|scope| {
        for worker in 0..8u64 {
            let reader = &reader;
            let expected = &expected;
            scope.spawn(move || {
                for step in 0..40u64 {
                    let offset = ((worker * 7919 + step * 104_729) * 61) % expected.len() as u64;
                    let size = [4096, 65_536, 300_000, 2_500_000][(step % 4) as usize];
                    let end = (offset as usize + size).min(expected.len());
                    assert_eq!(read(reader, offset, size), &expected[offset as usize..end]);
                }
            });
        }
    });
}

#[test]
fn open_main_reads_the_main_partition() {
    let free = pattern(4096, 1);
    let main = partition_data(70_000);
    let dmg = build_dmg(
        CompressionMethod::Zlib,
        16 * 1024,
        &[("Apple_Free", &free), ("Apple_HFSX", &main)],
    );
    let reader = PartitionReader::open_main(dmg).unwrap();
    let mut padded = main.clone();
    padded.resize(main.len().div_ceil(512) * 512, 0);
    assert_eq!(read(&reader, 0, padded.len()), padded);
}

#[test]
fn open_main_checks_the_data_fork() {
    let data = partition_data(40_000);
    let mut dmg = build_dmg(CompressionMethod::Zlib, 8192, &[("Apple_HFS", &data)]);
    dmg[100] ^= 0x40;
    let error = PartitionReader::open_main(dmg).err().unwrap();
    assert!(
        matches!(error, DppError::ChecksumMismatch { .. }),
        "{error:?}"
    );
}

#[test]
fn a_plist_beyond_the_end_of_the_file_is_refused_before_allocating() {
    let data = partition_data(40_000);
    let mut dmg = build_dmg(CompressionMethod::Zlib, 8192, &[("Apple_HFS", &data)]);
    // The plist length sits 224 bytes into the 512-byte trailer.
    let field = dmg.len() - 512 + 224;
    dmg[field..field + 8].copy_from_slice(&(u64::MAX / 2).to_be_bytes());
    let error = PartitionReader::open_main(dmg).err().unwrap();
    assert!(matches!(error, DppError::InvalidKolyHeader(_)), "{error:?}");
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn xz(data: &[u8]) -> Vec<u8> {
    let mut encoder =
        lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn run(block_type: BlockType, sector: u64, sectors: u64, offset: u64, length: u64) -> BlockRun {
    BlockRun {
        block_type,
        comment: 0,
        sector_number: sector,
        sector_count: sectors,
        compressed_offset: offset,
        compressed_length: length,
    }
}

fn koly(data_fork_offset: u64) -> KolyHeader {
    KolyHeader {
        magic: *crate::format::KOLY_MAGIC,
        version: 4,
        header_size: 512,
        flags: 1,
        running_data_fork_offset: 0,
        data_fork_offset,
        data_fork_length: 0,
        rsrc_fork_offset: 0,
        rsrc_fork_length: 0,
        segment_number: 1,
        segment_count: 1,
        segment_id: [0; 16],
        data_checksum_type: 0,
        data_checksum_size: 0,
        data_checksum: [0; 128],
        plist_offset: 0,
        plist_length: 0,
        reserved: [0; 64],
        master_checksum_type: 0,
        master_checksum_size: 0,
        master_checksum: [0; 128],
        image_variant: 1,
        sector_count: 0,
    }
}

fn partition(sectors: u64, block_runs: Vec<BlockRun>) -> PartitionEntry {
    PartitionEntry {
        name: "Apple_HFS".into(),
        id: 0,
        attributes: 0,
        block_map: MishHeader {
            magic: *crate::format::MISH_MAGIC,
            version: 1,
            first_sector: 0,
            sector_count: sectors,
            data_offset: 0,
            buffers_needed: 0,
            block_descriptor_count: 0,
            reserved: [0; 24],
            checksum_type: 0,
            checksum_size: 0,
            checksum: [0; 128],
            actual_block_count: block_runs.len() as u32,
            block_runs,
        },
    }
}

/// A source whose reads are counted.
struct Counted {
    bytes: Vec<u8>,
    reads: AtomicUsize,
}

impl ReadAt for Counted {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes.read_at(offset, buf)
    }

    fn size(&self) -> u64 {
        self.bytes.size()
    }
}

/// A hand-made block map: runs listed out of order, a gap, zlib and xz runs,
/// a stored run with a zero tail, two stored runs read in one piece, zero,
/// empty-ignore, comment and end entries, and a data fork after a header.
#[test]
fn block_maps_with_gaps_tails_and_every_entry_kind_read_as_declared() {
    let sector = 512usize;
    let first = pattern(4 * sector, 11);
    let second = pattern(3 * sector, 12);
    let stored_tail = pattern(700, 13);
    let back_to_back = pattern(4 * sector, 14);
    let mut fork = vec![0xEE; 64];
    let mut push = |bytes: &[u8]| {
        let offset = fork.len() as u64 - 64;
        fork.extend_from_slice(bytes);
        (offset, bytes.len() as u64)
    };
    let (zlib_at, zlib_len) = push(&zlib(&first));
    let (xz_at, xz_len) = push(&xz(&second));
    let (tail_at, tail_len) = push(&stored_tail);
    let (pair_at, _) = push(&back_to_back);
    let runs = vec![
        run(BlockType::Xz, 6, 3, xz_at, xz_len),
        run(BlockType::Comment, 0, 0, 0, 0),
        run(BlockType::Zlib, 0, 4, zlib_at, zlib_len),
        run(BlockType::Raw, 9, 2, tail_at, tail_len),
        run(BlockType::ZeroFill, 11, 1, 0, 0),
        run(BlockType::Raw, 12, 2, pair_at, 1024),
        run(BlockType::Raw, 14, 2, pair_at + 1024, 1024),
        run(BlockType::Ignore, 16, 1, 0, 0),
        run(BlockType::End, 20, 0, 0, 0),
    ];
    let mut expected = vec![0u8; 20 * sector];
    expected[..4 * sector].copy_from_slice(&first);
    expected[6 * sector..9 * sector].copy_from_slice(&second);
    expected[9 * sector..9 * sector + 700].copy_from_slice(&stored_tail);
    expected[12 * sector..16 * sector].copy_from_slice(&back_to_back);

    let reader = PartitionReader::new(fork, &koly(64), &partition(20, runs)).unwrap();
    check_read_shapes(&reader, &expected, sector);
    assert_eq!(
        reader
            .runs
            .iter()
            .map(|run| (run.start, run.len))
            .collect::<Vec<_>>(),
        [
            (0, 2048),
            (2048, 1024),
            (3072, 1536),
            (4608, 1024),
            (5632, 512),
            (6144, 2048),
            (8192, 2048)
        ],
        "gaps and zero, empty-ignore and back-to-back stored runs merge"
    );
}

#[test]
fn malformed_block_maps_are_refused() {
    let stored = vec![7u8; 4096];
    let cases = [
        (
            "overlap",
            vec![
                run(BlockType::Raw, 0, 4, 0, 2048),
                run(BlockType::Raw, 3, 2, 0, 1024),
            ],
        ),
        (
            "beyond the partition",
            vec![run(BlockType::Raw, 6, 4, 0, 2048)],
        ),
        ("beyond the file", vec![run(BlockType::Raw, 0, 8, 1, 4096)]),
        (
            "stores more than declared",
            vec![run(BlockType::Raw, 0, 1, 0, 513)],
        ),
        ("ADC", vec![run(BlockType::Adc, 0, 1, 0, 100)]),
        (
            "huge compressed run",
            vec![run(BlockType::Zlib, 0, 1 << 20, 0, 100)],
        ),
        (
            "sector overflow",
            vec![run(BlockType::Zlib, u64::MAX / 2, 1, 0, 100)],
        ),
    ];
    for (name, runs) in cases {
        let sectors = if name == "huge compressed run" {
            1 << 21
        } else {
            8
        };
        let result = PartitionReader::new(stored.as_slice(), &koly(0), &partition(sectors, runs));
        assert!(result.is_err(), "{name} accepted");
    }
}

#[test]
fn a_run_that_decodes_short_or_corrupt_fails_without_decoding_again() {
    let sector = 512usize;
    let good = pattern(2 * sector, 21);
    // A whole stream of half the declared length, and a stream whose zlib
    // header is broken.
    let short = zlib(&pattern(sector, 22));
    let mut corrupt = zlib(&pattern(2 * sector, 23));
    corrupt[..2].fill(0xFF);
    let mut fork = Vec::new();
    fork.extend_from_slice(&zlib(&good));
    let good_len = fork.len() as u64;
    fork.extend_from_slice(&short);
    fork.extend_from_slice(&corrupt);
    let runs = vec![
        run(BlockType::Zlib, 0, 2, 0, good_len),
        run(BlockType::Zlib, 2, 2, good_len, short.len() as u64),
        run(
            BlockType::Zlib,
            4,
            2,
            good_len + short.len() as u64,
            corrupt.len() as u64,
        ),
    ];
    let source = Counted {
        bytes: fork,
        reads: AtomicUsize::new(0),
    };
    let reader = PartitionReader::new(source, &koly(0), &partition(6, runs)).unwrap();
    assert_eq!(read(&reader, 0, 2 * sector), good);

    for (start, name) in [(2 * sector as u64, "short"), (4 * sector as u64, "corrupt")] {
        let mut whole = vec![0u8; 2 * sector];
        let error = reader.read_at(start, &mut whole).unwrap_err();
        assert!(
            matches!(error, DppError::Decompression(_)),
            "{name}: {error:?}"
        );
        let reads = reader.source.reads.load(Ordering::Relaxed);
        let mut part = vec![0u8; 100];
        let error = reader.read_at(start + 200, &mut part).unwrap_err();
        assert!(
            matches!(error, DppError::Decompression(_)),
            "{name}: {error:?}"
        );
        assert_eq!(
            reader.source.reads.load(Ordering::Relaxed),
            reads,
            "{name} decoded again"
        );
    }
    assert_eq!(read(&reader, 100, 300), &good[100..400]);
}

#[test]
fn partial_reads_decode_a_run_once() {
    let data = partition_data(64 * 1024);
    let dmg = build_dmg(CompressionMethod::Zlib, 32 * 1024, &[("Apple_HFS", &data)]);
    let expected = extracted(&dmg);
    let source = Counted {
        bytes: dmg,
        reads: AtomicUsize::new(0),
    };
    let reader = PartitionReader::open_main(source).unwrap();
    let opened = reader.source.reads.load(Ordering::Relaxed);
    for offset in (0..32 * 1024).step_by(4096) {
        assert_eq!(
            read(&reader, offset as u64, 4096),
            &expected[offset..offset + 4096]
        );
    }
    assert_eq!(reader.source.reads.load(Ordering::Relaxed), opened + 1);
}

#[test]
fn the_cache_keeps_the_most_recent_runs_within_its_budget() {
    let mut cache = DecodedRuns::default();
    let run = |len: usize| Decoded::Bytes(vec![0u8; len].into());
    for index in 0..40 {
        cache.insert(index, run(1024 * 1024));
    }
    assert!(cache.bytes <= CACHE_BYTES);
    assert!(cache.get(39).is_some() && cache.get(0).is_none());
    cache.insert(100, run(CACHE_BYTES + 1));
    assert_eq!(cache.entries.len(), 1);
    assert!(cache.get(100).is_some());
}
