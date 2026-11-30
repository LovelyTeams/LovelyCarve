//! Reads of 2 MiB and more decode their chunks in parallel jobs and must return
//! exactly what one sequential pass returns, short chunks included.
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

use ad1::testfix::{self, Node};
use ad1::Ad1Reader;
use std::io::Write as _;

const MARGIN: usize = 512;
const CHUNK: usize = testfix::CHUNK_SIZE as usize;

fn rd_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Logical offset of the item named `name`, walking the tree from the first item.
fn item_offset(bytes: &[u8], name: &str) -> u64 {
    let mut stack = vec![rd_u64(bytes, MARGIN + 0x24)];
    while let Some(addr) = stack.pop() {
        if addr == 0 {
            continue;
        }
        let base = MARGIN + addr as usize;
        let name_len = u32::from_le_bytes(bytes[base + 0x2c..base + 0x30].try_into().unwrap());
        if &bytes[base + 0x30..base + 0x30 + name_len as usize] == name.as_bytes() {
            return addr;
        }
        stack.push(rd_u64(bytes, base));
        stack.push(rd_u64(bytes, base + 0x08));
    }
    panic!("item {name} not found");
}

/// Compressible stretches between incompressible ones.
fn data(len: usize) -> Vec<u8> {
    let noise = testfix::incompressible(len);
    (0..len)
        .map(|index| {
            if (index / 50_000) % 2 == 0 {
                (index / 97) as u8
            } else {
                noise[index]
            }
        })
        .collect()
}

fn open(bytes: &[u8]) -> (tempfile::TempDir, Ad1Reader) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bulk.ad1");
    std::fs::write(&path, bytes).unwrap();
    let reader = Ad1Reader::open(&path).unwrap();
    (dir, reader)
}

fn read(reader: &Ad1Reader, offset: u64, len: usize) -> Vec<u8> {
    let entry = reader
        .entries()
        .iter()
        .find(|entry| entry.path == "root/big.bin")
        .unwrap();
    let mut buf = vec![0xA5; len];
    let count = reader.read_at(entry, offset, &mut buf).unwrap();
    buf.truncate(count);
    buf
}

#[test]
fn large_reads_split_into_jobs_match_the_data() {
    let expected = data(9 * 1024 * 1024 + 777);
    let built = testfix::build(Node::Dir(
        "root",
        vec![Node::File("big.bin", expected.clone())],
    ));
    let (_dir, reader) = open(&built.bytes);
    assert_eq!(read(&reader, 0, expected.len() + 10), expected);
    for offset in [
        1,
        CHUNK - 1,
        CHUNK,
        1024 * 1024 + 3,
        expected.len() - 2_500_000,
    ] {
        for len in [2 * 1024 * 1024, 3 * 1024 * 1024 + 11, 5 * 1024 * 1024] {
            let end = (offset + len).min(expected.len());
            assert_eq!(
                read(&reader, offset as u64, len),
                &expected[offset..end],
                "offset {offset} len {len}"
            );
        }
    }
}

#[test]
fn a_short_chunk_ends_a_large_read_where_it_ends() {
    let expected = data(8 * 1024 * 1024);
    let built = testfix::build(Node::Dir(
        "root",
        vec![Node::File("big.bin", expected.clone())],
    ));
    let mut bytes = built.bytes;
    // Chunk 40 becomes a valid stream of only 16 bytes.
    let item = item_offset(&bytes, "big.bin");
    let zlib_addr = rd_u64(&bytes, MARGIN + item as usize + 0x18) as usize;
    let chunk = MARGIN + rd_u64(&bytes, MARGIN + zlib_addr + 8 + 40 * 8) as usize;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&[0u8; 16]).unwrap();
    let short = encoder.finish().unwrap();
    bytes[chunk..chunk + short.len()].copy_from_slice(&short);
    let (_dir, reader) = open(&bytes);

    let read = read(&reader, 0, expected.len());
    assert_eq!(read.len(), 40 * CHUNK + 16);
    assert_eq!(&read[..40 * CHUNK], &expected[..40 * CHUNK]);
    assert_eq!(&read[40 * CHUNK..], &[0u8; 16]);
}
