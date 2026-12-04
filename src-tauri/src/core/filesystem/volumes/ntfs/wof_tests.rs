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

#[test]
fn xpress_chunks_decode_as_an_independent_codec_does() {
    use ntfs::{XpressChunk, XpressDecoder};
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move |limit: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 16) as usize % limit
    };
    let mut decoder = Box::<XpressDecoder>::default();
    let mut chunks = Vec::new();
    for number in 0..60 {
        let mut content = Vec::new();
        let length = 1 + random(16384);
        let letters = 2 + random(254);
        while content.len() < length {
            // Literals, then matches that are near or far, short or long.
            content.extend((0..random(30)).map(|_| random(letters) as u8));
            let (near, short) = (random(15), random(11));
            let distance = 1 + random(1 << near);
            let count = 3 + random(8 << short);
            if distance <= content.len() {
                for _ in 0..count {
                    content.push(content[content.len() - distance]);
                }
            }
        }
        content.truncate(length);
        // Content that does not get smaller is never stored this way.
        if let Some(stored) = ms_compress::xpress_encode::compress_xpress(&content, length).unwrap()
        {
            chunks.push((stored, content));
        }
        assert!(number < 30 || chunks.len() > 10);
    }
    let mut decoded: Vec<_> = chunks
        .iter()
        .map(|(_, content)| vec![0; content.len()])
        .collect();
    let mut jobs: Vec<_> = chunks
        .iter()
        .zip(&mut decoded)
        .map(|((stored, _), output)| XpressChunk { stored, output })
        .collect();
    decoder.decompress(&mut jobs).unwrap();
    assert!(chunks.iter().map(|(_, content)| content).eq(&decoded));

    let mut refused = 0;
    for _ in 0..3000 {
        let (stored, content) = &chunks[random(chunks.len())];
        let mut stored = stored.clone();
        let mut length = content.len();
        match random(3) {
            0 => stored.truncate(random(stored.len())),
            1 => length = 1 + random(length),
            _ => {
                let place = random(stored.len());
                stored[place] = random(256) as u8;
            }
        }
        let mut expected = vec![0; length];
        let mut output = vec![0; length];
        let reference = ms_compress::decompress_xpress_huffman_buffer(&stored, &mut expected);
        let result = decoder.decompress(&mut [XpressChunk {
            stored: &stored,
            output: &mut output,
        }]);
        assert_eq!(
            reference.is_ok(),
            result.is_ok(),
            "{reference:?} {result:?}"
        );
        match reference {
            Ok(_) => assert_eq!(expected, output),
            Err(_) => refused += 1,
        }
    }
    assert!((500..2900).contains(&refused), "{refused}");
}
