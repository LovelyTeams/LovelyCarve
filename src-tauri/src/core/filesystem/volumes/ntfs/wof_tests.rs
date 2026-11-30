//! WOF files of many chunks: reads cross offset-table windows, split into
//! groups of stored chunks, and start and end inside chunks.
use super::*;

/// 47 XPRESS4K chunks, every third stored raw, the last one short.
fn many_chunks() -> (Vec<u8>, Vec<u8>) {
    let encoded = include_bytes!("testdata/wof_xpress_4096.bin").as_slice();
    let decoded = b"LovelyCarve WOF XPRESS oracle 0123456789\n".repeat(1000)[..4096].to_vec();
    let mut whole = Vec::new();
    let mut raw = Vec::new();
    for index in 0..47usize {
        let length = if index == 46 { 3096 } else { 4096 };
        if index % 3 == 0 || index == 46 {
            let bytes: Vec<u8> = (0..length).map(|at| (index * 7 + at / 13) as u8).collect();
            whole.extend_from_slice(&bytes);
            raw.push(bytes);
        } else {
            whole.extend_from_slice(&decoded);
            raw.push(Vec::new());
        }
    }
    let chunks: Vec<&[u8]> = raw
        .iter()
        .map(|bytes| {
            if bytes.is_empty() {
                encoded
            } else {
                bytes.as_slice()
            }
        })
        .collect();
    (wof_image(0, &whole, &chunks), whole)
}

#[test]
fn reads_of_many_chunks_cross_windows_and_groups() {
    let (bytes, whole) = many_chunks();
    assert_all_reads(&bytes, &whole);
    let (_file, image) = open_image(&bytes);
    let volume = NtfsVolume::open(&image, &image.partitions[0]).unwrap();
    for start in [
        0,
        1,
        4095,
        4096,
        4097,
        5 * 4096 + 3,
        20 * 4096 - 1,
        whole.len() - 4000,
    ] {
        for length in [
            1,
            4095,
            4096,
            4097,
            3 * 4096 + 5,
            10 * 4096,
            100_000,
            usize::MAX / 2,
        ] {
            let end = whole.len().min(start.saturating_add(length));
            assert_eq!(
                volume
                    .read_range(16, start as u64, length.min(1 << 20))
                    .unwrap(),
                whole[start..end.min(start + (1 << 20))],
                "start {start} length {length}"
            );
        }
    }
}
