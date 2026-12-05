//! Reads of an open file through its positioned reader ([`RangeRead`]).
//!
//! A volume that opens a file once and reads it at any offset has no other
//! read path: whole files, ranges and streams are the same reads.

use std::io::{self, Read, Seek, SeekFrom};

use anyhow::Result;

use crate::core::filesystem::fs_dispatch::RangeRead;

/// Fills `buffer` from `offset` of a seekable stream and returns the bytes
/// read, fewer than `buffer.len()` only at its end.
pub(crate) fn read_stream_at(
    stream: &mut (impl Read + Seek + ?Sized),
    offset: u64,
    buffer: &mut [u8],
) -> io::Result<usize> {
    stream.seek(SeekFrom::Start(offset))?;
    let mut filled = 0;
    while filled < buffer.len() {
        match stream.read(&mut buffer[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

/// Fills `buffer` from `offset` of a file mapped as `content` and returns the
/// bytes copied, fewer than `buffer.len()` only at its end.
pub(crate) fn copy_at(content: &[u8], offset: u64, buffer: &mut [u8]) -> usize {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(content.len());
    let count = buffer.len().min(content.len() - start);
    buffer[..count].copy_from_slice(&content[start..start + count]);
    count
}

/// The bytes `[offset, offset + length)` of a file of `size` bytes, cut short
/// at its end.
pub(crate) fn read_range(
    read_at: RangeRead<'_>,
    size: u64,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>> {
    let available = usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX);
    let mut bytes = vec![0; available.min(length)];
    let read = read_at(offset, &mut bytes)?;
    bytes.truncate(read);
    Ok(bytes)
}

/// Hands `[offset, end)` of a file, cut short at its end, to `visitor` in slabs
/// of `chunk_size` and returns the bytes delivered.
pub(crate) fn stream(
    read_at: RangeRead<'_>,
    offset: u64,
    end: u64,
    chunk_size: usize,
    visitor: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    let mut buffer = Vec::new();
    let mut position = offset;
    while position < end {
        let left = usize::try_from(end - position).unwrap_or(usize::MAX);
        let want = left.min(chunk_size.max(1));
        if buffer.len() < want {
            buffer.resize(want, 0);
        }
        let read = read_at(position, &mut buffer[..want])?;
        if read > 0 {
            visitor(&buffer[..read])?;
        }
        position += read as u64;
        if read < want {
            break;
        }
    }
    Ok(position - offset)
}

/// Checks that every read path of a session returns the bytes of `content` for
/// the file `id`.
#[cfg(test)]
pub(crate) fn assert_reads_alike(
    session: &mut crate::core::filesystem::tree::fs_tree::FsSession<'_>,
    id: &str,
    content: &[u8],
) {
    // Not `assert_eq`: a difference would print the whole file.
    let whole = session.read_file_limited(id, usize::MAX);
    assert!(whole.unwrap() == content, "{id}: whole file");
    let mut streamed = Vec::new();
    let collect = |chunk: &[u8]| {
        streamed.extend_from_slice(chunk);
        Ok(())
    };
    let delivered = session.stream_file(id, 1000, collect).unwrap();
    assert_eq!(delivered, content.len() as u64, "{id}");
    assert!(streamed == content, "{id}: stream");
    let size = content.len();
    for (offset, length) in [
        (0, 1),
        (0, size + 1),
        (size / 3, size / 2),
        (size / 2, size),
        (65_530, 10),
        (65_536, 65_536),
        (size - 5, 100),
        (size, 1),
        (size + 9, 1),
    ] {
        let expected =
            &content[offset.min(size)..(offset + length).min(size).max(offset.min(size))];
        let at = format!("{id} at {offset}");
        let direct = session.read_range_direct(id, offset as u64, length);
        assert!(direct.unwrap().unwrap() == expected, "{at}: range");
        let mut buffer = vec![0xa5; length];
        let read = session.with_range_reader(id, |read_at| {
            // The reader stays open, and a file can be read back to front.
            read_at(0, &mut [0; 7]).unwrap();
            read_at(offset as u64, &mut buffer).unwrap()
        });
        let read = read.unwrap().unwrap();
        assert!(buffer[..read] == *expected, "{at}: in place");
        let mut streamed = Vec::new();
        let collect = |chunk: &[u8]| {
            streamed.extend_from_slice(chunk);
            Ok(())
        };
        let delivered =
            session.stream_file_range(id, offset as u64, length as u64, 30_000, collect);
        assert_eq!(delivered.unwrap(), expected.len() as u64, "{at}");
        assert!(streamed == expected, "{at}: ranged stream");
    }
}
