//! Apple `decmpfs` transparent filesystem compression.
//!
//! macOS stores a compressed file's bytes in the `com.apple.decmpfs` extended
//! attribute, or in the file's resource fork, and leaves the data fork empty.
//! A reader that walks only the data fork returns nothing for such a file
//! while `stat` still reports the full logical size — most files on a macOS
//! system volume are stored this way.
//!
//! This crate turns that attribute, plus the resource fork when the attribute
//! points at one, back into file contents. It is filesystem agnostic: callers
//! such as `hfsplus` and `apfs` supply the bytes.
//!
//! ```
//! # fn main() -> Result<(), cmpfs::CmpfsError> {
//! let xattr = /* contents of com.apple.decmpfs */
//! #     { let mut v = vec![0x66, 0x70, 0x6d, 0x63, 1, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0];
//! #       v.extend_from_slice(b"hello"); v };
//! let header = cmpfs::Header::parse(&xattr)?;
//! if header.storage() == cmpfs::Storage::Xattr {
//!     assert_eq!(cmpfs::decompress(&xattr, None)?, b"hello");
//! }
//! # Ok(()) }
//! ```
//!
//! # Format
//!
//! The attribute opens with a 16-byte little-endian header — magic, type,
//! uncompressed size — described in `bsd/sys/decmpfs.h` in xnu. Only type 1 is
//! named there; types 3 and above live in Apple's closed AppleFSCompression,
//! so the layouts below are taken from two independent readers, `libarchive`
//! and `apfs-fuse`. Where only one covers a case it is marked provisional in
//! the source. See `docs/FORMATS.md`.

mod error;
mod reader;

pub use error::{CmpfsError, Result};
pub use reader::Reader;

use std::cell::Cell;
use std::io::{Cursor, Read};

/// Extended attribute holding the compression header.
pub const XATTR_NAME: &str = "com.apple.decmpfs";

/// Extended attribute holding the resource fork, on filesystems that store it
/// as one. HFS+ has a real resource fork instead.
pub const RESOURCE_FORK_XATTR_NAME: &str = "com.apple.ResourceFork";

/// `cmpf`, little-endian, at the start of the attribute.
pub const MAGIC: u32 = 0x636d_7066;

/// Size of the attribute header preceding any inline payload.
pub const HEADER_SIZE: usize = 16;

/// Uncompressed size of one compression block.
pub const BLOCK_SIZE: usize = 0x1_0000;

/// What an extended attribute is, once transparent compression is accounted
/// for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XattrKind {
    /// An ordinary attribute — a quarantine tag, Finder info, a code
    /// signature. Part of the file as the user sees it.
    User,
    /// Machinery for transparent compression. macOS hides these from
    /// userspace; a reader that resolves compression has already consumed
    /// them, and writing one onto an extracted file makes that file
    /// unreadable on macOS, because the attribute declares a data fork that
    /// is no longer empty.
    Compression,
}

/// Classify an extended attribute by name.
///
/// [`XATTR_NAME`] is always machinery. [`RESOURCE_FORK_XATTR_NAME`] is only
/// machinery on a compressed file: on an uncompressed one it is user data — an
/// icon, a classic resource map — so a name alone cannot decide. Darwin draws
/// the same line in `decmpfs_hides_xattr` (xnu `bsd/kern/decmpfs.c`), which
/// returns 0 for the resource fork when
/// `!decmpfs_fast_file_is_compressed(cp)`.
pub fn classify_xattr(name: &str, file_is_compressed: bool) -> XattrKind {
    let is_machinery =
        name == XATTR_NAME || (file_is_compressed && name == RESOURCE_FORK_XATTR_NAME);
    if is_machinery {
        XattrKind::Compression
    } else {
        XattrKind::User
    }
}

/// Where a compression type keeps its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// Immediately after the header, in the `com.apple.decmpfs` attribute.
    Xattr,
    /// In the file's resource fork.
    ResourceFork,
    /// Nowhere on this volume: the file is a placeholder for content stored
    /// remotely.
    Dataless,
    /// Type not recognised. Reported rather than guessed, since guessing wrong
    /// means reading an unrelated fork.
    Unknown,
}

/// The `com.apple.decmpfs` attribute header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Compression type. See [`Storage`] for the ones this crate places.
    pub compression_type: u32,
    /// Logical size of the file once decompressed.
    pub uncompressed_size: u64,
}

impl Header {
    /// Parse the header from the start of a `com.apple.decmpfs` attribute.
    pub fn parse(xattr: &[u8]) -> Result<Self> {
        let magic = le_u32(xattr, 0)?;
        if magic != MAGIC {
            return Err(CmpfsError::InvalidMagic(magic));
        }
        Ok(Header {
            compression_type: le_u32(xattr, 4)?,
            uncompressed_size: le_u64(xattr, 8)?,
        })
    }

    /// Where this type's payload lives.
    ///
    /// Call this before fetching a resource fork, so the fork is read only
    /// when it is needed.
    pub fn storage(&self) -> Storage {
        match self.compression_type {
            1 | 3 | 7 | 9 | 11 | 13 => Storage::Xattr,
            4 | 8 | 10 | 12 | 14 => Storage::ResourceFork,
            // DATALESS_CMPFS_TYPE and DATALESS_PKG_CMPFS_TYPE, xnu
            // `bsd/sys/decmpfs.h`.
            0x8000_0001 | 0x8000_0002 => Storage::Dataless,
            _ => Storage::Unknown,
        }
    }
}

/// Decompress a file from its `com.apple.decmpfs` attribute.
///
/// `resource_fork` is required when [`Header::storage`] returns
/// [`Storage::ResourceFork`] and ignored otherwise. [`Reader`] reads a part of
/// a file without decoding the rest.
///
/// Fails rather than returning a short buffer when the payload does not
/// produce exactly [`Header::uncompressed_size`] bytes: the return type cannot
/// express "complete except for a hole", so a caller could not tell the
/// difference.
pub fn decompress(xattr: &[u8], resource_fork: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut reader = Reader::open(xattr, resource_fork.map(Cursor::new))?;
    // One byte more than the file, for the last block to decode in place.
    let mut data = vec![0; reader.size() + 1];
    let filled = reader.fill(&mut data)?;
    data.truncate(filled);
    Ok(data)
}

/// Decode a payload stored in the attribute.
fn decode_inline(compression_type: u32, payload: &[u8], size: usize) -> Result<Vec<u8>> {
    // One byte more than the file, for the overflow check.
    let mut data = vec![0; size + 1];
    let decoded = match compression_type {
        // "uncompressed data in xattr" — xnu `bsd/sys/decmpfs.h`, `CMP_Type1`.
        // The only type xnu names, and it carries no marker byte.
        1 => store(payload, &mut data),
        3 => decode_zlib(payload, &mut data)?,
        7 => decode_lzvn(payload, &mut data)?,
        // PROVISIONAL: apfs-fuse alone covers type 9, and asserts the marker
        // rather than testing it. Verified here so an unexpected byte fails
        // instead of silently shifting the output by one.
        9 => strip_marker(payload, 0xCC, &mut data)?,
        11 => decode_lzfse(payload, &mut data)?,
        // LZBITMAP (13). No Rust decoder exists; reported rather than guessed.
        other => return Err(CmpfsError::Unsupported(other)),
    };
    if decoded != size {
        return Err(CmpfsError::CorruptedData(format!(
            "decompressed {decoded} bytes, header declared {size}"
        )));
    }
    data.truncate(size);
    Ok(data)
}

/// Decode one resource-fork block (see [`Reader`]).
fn decode_block(compression_type: u32, data: &[u8], output: &mut [u8]) -> Result<usize> {
    match compression_type {
        4 => decode_zlib(data, output),
        8 => decode_lzvn(data, output),
        // libfsapfs_compression.c uses 0xcc for RAW blocks, like type 9.
        10 => strip_marker(data, 0xcc, output),
        12 => decode_lzfse(data, output),
        other => Err(CmpfsError::Unsupported(other)),
    }
}

// --- codecs ----------------------------------------------------------------

thread_local! {
    /// This thread's zlib inflater, reset for every block. A new inflater
    /// allocates its state and 32 KiB window (one block of about 45 KiB with
    /// the zlib-rs backend), and with many threads decoding blocks those
    /// allocations queue on the process heap.
    static INFLATER: Cell<Option<flate2::Decompress>> = const { Cell::new(None) };
    /// This thread's LZFSE ring decoder, kept between blocks. A new one
    /// allocates a 512 KiB output ring and its literal and match buffers for
    /// every 64 KiB block.
    static LZFSE: Cell<Option<lzfse_rust::LzfseRingDecoder>> = const { Cell::new(None) };
}

// Every codec decodes into `output`, one byte longer than the data should be,
// and returns the decoded length: a stream that decodes past its size shows as
// the extra byte.

/// zlib, or stored bytes behind a marker.
///
/// RFC 1950 fixes the low nibble of the zlib CMF byte at 8, so a byte whose
/// low nibble is `0xf` cannot open a zlib stream. libarchive writes exactly
/// `0xff` and tests for it; apfs-fuse tests the nibble. Testing the nibble
/// accepts both.
fn decode_zlib(data: &[u8], output: &mut [u8]) -> Result<usize> {
    let (first, stored) = split_marker(data)?;
    if first & 0x0f == 0x0f {
        return Ok(store(stored, output));
    }
    let mut inflater = match INFLATER.with(Cell::take) {
        Some(mut inflater) => {
            inflater.reset(true);
            inflater
        }
        None => flate2::Decompress::new(true),
    };
    let status = inflater.decompress(data, output, flate2::FlushDecompress::Finish);
    let decoded = inflater.total_out() as usize;
    INFLATER.with(|cell| cell.set(Some(inflater)));
    status.map_err(|e| CmpfsError::Decompression(format!("zlib: {e}")))?;
    Ok(decoded)
}

/// LZVN, or stored bytes behind the `0x06` marker — the LZVN end-of-stream
/// opcode, which no compressed block can begin with.
fn decode_lzvn(data: &[u8], output: &mut [u8]) -> Result<usize> {
    let (first, stored) = split_marker(data)?;
    if first == 0x06 {
        return Ok(store(stored, output));
    }
    let expected = output.len() - 1;
    lzvn::decode_into(data, &mut output[..expected])
        .map_err(|e| CmpfsError::Decompression(format!("lzvn: {e}")))
}

fn decode_lzfse(data: &[u8], output: &mut [u8]) -> Result<usize> {
    if let Some(stored) = data.strip_prefix(&[0xff]) {
        return Ok(store(stored, output));
    }
    // A decoder that failed is not kept: the next block starts with a new one.
    let mut decoder = LZFSE.with(Cell::take).unwrap_or_default();
    let mut stream = decoder.reader_bytes(data);
    let mut decoded = 0;
    while decoded < output.len() {
        match stream.read(&mut output[decoded..]) {
            Ok(0) => break,
            Ok(count) => decoded += count,
            Err(e) => return Err(CmpfsError::Decompression(format!("lzfse: {e:?}"))),
        }
    }
    LZFSE.with(|cell| cell.set(Some(decoder)));
    Ok(decoded)
}

fn strip_marker(data: &[u8], marker: u8, output: &mut [u8]) -> Result<usize> {
    let (first, stored) = split_marker(data)?;
    if first != marker {
        return Err(CmpfsError::CorruptedData(format!(
            "expected stored-data marker {marker:#04x}, found {first:#04x}"
        )));
    }
    Ok(store(stored, output))
}

/// Copies stored bytes as far as `output` takes them and returns their length.
fn store(data: &[u8], output: &mut [u8]) -> usize {
    let count = data.len().min(output.len());
    output[..count].copy_from_slice(&data[..count]);
    data.len()
}

fn split_marker(data: &[u8]) -> Result<(u8, &[u8])> {
    data.split_first()
        .map(|(first, rest)| (*first, rest))
        .ok_or(CmpfsError::Truncated { need: 1, have: 0 })
}

// --- helpers ---------------------------------------------------------------

fn le_u32(buf: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(fixed::<4>(buf, offset)?))
}

fn le_u64(buf: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(fixed::<8>(buf, offset)?))
}

fn be_u32(buf: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(fixed::<4>(buf, offset)?))
}

fn fixed<const N: usize>(buf: &[u8], offset: usize) -> Result<[u8; N]> {
    let end = offset
        .checked_add(N)
        .ok_or_else(|| CmpfsError::CorruptedData(format!("offset {offset} overflows")))?;
    let bytes = buf.get(offset..end).ok_or(CmpfsError::Truncated {
        need: end,
        have: buf.len(),
    })?;
    bytes.try_into().map_err(|_| CmpfsError::Truncated {
        need: end,
        have: buf.len(),
    })
}

#[cfg(test)]
mod tests;
