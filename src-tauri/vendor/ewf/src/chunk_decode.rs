//! LovelyCarve compatibility patch: bounded decoding, checksums and EWF2 flags.
//!
//! A chunk decodes straight into a caller page of exactly `chunk_size` bytes.
//! zlib streams inflate in one `Finish` call, so there is no buffered reader,
//! no sliding-window copy and no growing output vector; stored chunks are
//! checked in place and copied once.
use std::cell::Cell;
use std::io::Read;

use flate2::{Decompress, FlushDecompress, Status};

use crate::error::{EwfError, Result};
use crate::ewf2::CompressionMethod;
use crate::sections::{adler32, Chunk};
use crate::segment_source::SegmentSource;

/// Room for incompressible zlib/bzip2 streams beyond the chunk size.
const STORED_HEADROOM: u64 = 1024 * 1024;

/// Largest chunk the decoder accepts.
const MAX_DECODED_CHUNK: u64 = 128 * 1024 * 1024;

/// Buffers larger than this are freed instead of kept for the next decode, so
/// a thread retains at most two of them.
const MAX_KEPT_BUFFER: usize = 256 * 1024;

/// Largest buffer a thread keeps for the stored bytes of a bulk run.
const MAX_KEPT_RUN: usize = 2 * 1024 * 1024;

thread_local! {
    /// This thread's stored-bytes buffer for single-chunk decodes.
    static STORED: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    /// This thread's buffer for the stored bytes of a bulk run of chunks.
    static RUN: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    /// A page the chunk LRU evicted, reused by this thread's next cached
    /// decode, so a steady stream of small reads allocates no page memory.
    static SPARE_PAGE: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    /// This thread's zlib inflater, reset for every chunk. A new inflater
    /// allocates its state and 32 KiB window each time (one block of about
    /// 45 KiB with the zlib-rs backend). With many threads decoding chunks
    /// those allocations queue on the process heap: on Windows, 16 threads
    /// reading through readers of their own got through less than 8 did.
    static INFLATER: Cell<Option<Decompress>> = const { Cell::new(None) };
}

/// Run `operation` with this thread's stored-bytes buffer. The buffer is taken
/// out of its cell meanwhile, so a nested read on the same thread (an EWF
/// segment stored inside other EWF evidence) simply allocates its own.
pub(crate) fn with_stored<T>(operation: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    let mut stored = STORED.with(Cell::take);
    let result = operation(&mut stored);
    if stored.capacity() <= MAX_KEPT_BUFFER {
        STORED.with(|cell| cell.set(stored));
    }
    result
}

/// Run `operation` with this thread's buffer for the stored bytes of a bulk
/// run of chunks, kept between runs up to [`MAX_KEPT_RUN`].
pub(crate) fn with_run<T>(operation: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    let mut run = RUN.with(Cell::take);
    let result = operation(&mut run);
    if run.capacity() <= MAX_KEPT_RUN {
        RUN.with(|cell| cell.set(run));
    }
    result
}

/// A page of `len` bytes for a cached decode: this thread's spare page when it
/// has one. Its previous contents are overwritten by a successful decode.
pub(crate) fn take_page(len: usize) -> Vec<u8> {
    let mut page = SPARE_PAGE.with(Cell::take);
    page.resize(len, 0);
    page
}

/// Keep an evicted page for this thread's next cached decode.
pub(crate) fn recycle_page(page: Vec<u8>) {
    if page.capacity() <= MAX_KEPT_BUFFER {
        SPARE_PAGE.with(|cell| cell.set(page));
    }
}

/// The chunk's declared on-disk size, refused before any allocation when it
/// exceeds what a bounded decode can need.
pub(crate) fn stored_len(chunk: &Chunk, chunk_size: u64) -> Result<usize> {
    let stored_size = chunk.size();
    if stored_size > chunk_size.saturating_add(STORED_HEADROOM) || chunk_size > MAX_DECODED_CHUNK {
        return Err(EwfError::Parse(
            "EWF chunk exceeds bounded decoder size".into(),
        ));
    }
    usize::try_from(stored_size)
        .map_err(|_| EwfError::Parse("EWF chunk exceeds address space".into()))
}

/// Read one chunk's stored bytes from `source` into `stored` (reused across
/// calls), then decode them into `page`.
pub(crate) fn decode_into(
    source: &SegmentSource,
    chunk: &Chunk,
    method: CompressionMethod,
    required: u64,
    page: &mut [u8],
    stored: &mut Vec<u8>,
) -> Result<()> {
    let stored_size = stored_len(chunk, page.len() as u64)?;
    stored.resize(stored_size, 0);
    let count = source.read_at(&mut stored[..stored_size], chunk.offset())?;
    decode_stored(&stored[..count], chunk, method, required, page)
}

/// Decode a chunk from the bytes its segment returned for the chunk's range
/// (shorter than declared only at the end of the segment) into `page`, whose
/// length is the chunk size. At least `required` bytes must decode; only the
/// image's final chunk may decode short, and its tail is zero-filled.
pub(crate) fn decode_stored(
    stored: &[u8],
    chunk: &Chunk,
    method: CompressionMethod,
    required: u64,
    page: &mut [u8],
) -> Result<()> {
    let chunk_size = page.len() as u64;
    let flags = chunk.v2_flags();
    let pattern = flags.is_some_and(|value| value & 5 == 5);
    let checksum = flags.map_or(!chunk.compressed(), |value| value & 2 != 0);
    let decoded = if pattern {
        if stored.len() != 8 {
            return Err(EwfError::Parse(
                "EWF2 pattern fill must contain 8 bytes".into(),
            ));
        }
        for piece in page.chunks_mut(8) {
            piece.copy_from_slice(&stored[..piece.len()]);
        }
        page.len()
    } else if chunk.compressed() {
        let decoded = match method {
            CompressionMethod::Zlib => inflate(stored, page)?,
            CompressionMethod::Bzip2 => read_bounded(bzip2::read::BzDecoder::new(stored), page)?,
            CompressionMethod::None => {
                return Err(EwfError::Parse(
                    "compressed EWF chunk without compression method".into(),
                ))
            }
        };
        check_length(decoded, required, chunk_size)?;
        decoded
    } else {
        if stored.len() as u64 != chunk.size() {
            return Err(EwfError::Parse("truncated uncompressed EWF chunk".into()));
        }
        let payload = if checksum {
            let payload_size = stored
                .len()
                .checked_sub(4)
                .ok_or_else(|| EwfError::Parse("missing EWF chunk checksum".into()))?;
            let (payload, stored_checksum) = stored.split_at(payload_size);
            if adler32(payload).to_le_bytes() != stored_checksum {
                return Err(EwfError::Parse(
                    "EWF chunk Adler-32 checksum mismatch".into(),
                ));
            }
            payload
        } else {
            stored
        };
        check_length(payload.len(), required, chunk_size)?;
        page[..payload.len()].copy_from_slice(payload);
        payload.len()
    };
    // Only the final partial chunk may be shorter than the nominal chunk size.
    page[decoded..].fill(0);
    Ok(())
}

fn check_length(decoded: usize, required: u64, chunk_size: u64) -> Result<()> {
    if (decoded as u64) < required || decoded as u64 > chunk_size {
        return Err(EwfError::Parse(format!(
            "decoded EWF chunk length {decoded} outside {required}..={chunk_size}"
        )));
    }
    Ok(())
}

/// Inflate one zlib stream into `page` with a single `Finish` call. Returns the
/// decoded length, or `page.len() + 1` when the stream holds more than a page.
/// A stream that ends early (no trailer) returns what it decoded, so the length
/// check decides — the same acceptance as reading the stream to its end.
fn inflate(stored: &[u8], page: &mut [u8]) -> Result<usize> {
    let mut inflater = match INFLATER.with(Cell::take) {
        Some(mut inflater) => {
            inflater.reset(true);
            inflater
        }
        None => Decompress::new(true),
    };
    let decoded = inflate_with(&mut inflater, stored, page);
    INFLATER.with(|cell| cell.set(Some(inflater)));
    decoded
}

/// [`inflate`] with a freshly reset `inflater`.
fn inflate_with(inflater: &mut Decompress, stored: &[u8], page: &mut [u8]) -> Result<usize> {
    let decompression = |error: flate2::DecompressError| EwfError::Decompression(error.to_string());
    let status = inflater
        .decompress(stored, page, FlushDecompress::Finish)
        .map_err(decompression)?;
    let decoded = inflater.total_out() as usize;
    if status == Status::StreamEnd || decoded < page.len() {
        return Ok(decoded);
    }
    // The page is full but the stream has not ended: one more byte of output
    // means the chunk decodes larger than the chunk size.
    let consumed = (inflater.total_in() as usize).min(stored.len());
    let mut probe = [0u8; 1];
    inflater
        .decompress(&stored[consumed..], &mut probe, FlushDecompress::Finish)
        .map_err(decompression)?;
    Ok(if inflater.total_out() as usize > decoded {
        page.len() + 1
    } else {
        decoded
    })
}

/// Fill `page` from a streaming decoder. Returns the decoded length, or
/// `page.len() + 1` when the stream continues past a full page.
fn read_bounded(mut decoder: impl Read, page: &mut [u8]) -> Result<usize> {
    let decompression = |error: std::io::Error| EwfError::Decompression(error.to_string());
    let mut decoded = 0;
    while decoded < page.len() {
        match decoder.read(&mut page[decoded..]) {
            Ok(0) => return Ok(decoded),
            Ok(count) => decoded += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(decompression(error)),
        }
    }
    let mut probe = [0u8; 1];
    loop {
        match decoder.read(&mut probe) {
            Ok(0) => return Ok(decoded),
            Ok(_) => return Ok(decoded + 1),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(decompression(error)),
        }
    }
}
