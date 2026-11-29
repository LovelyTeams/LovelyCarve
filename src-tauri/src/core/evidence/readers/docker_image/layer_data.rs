//! Bytes of one Docker / OCI image layer.
//!
//! An uncompressed layer is a slice of the archive mmap. A compressed layer is
//! decoded once while the image opens: up to [`IN_MEMORY_LIMIT`] it stays on
//! the heap, beyond that it streams into an anonymous delete-on-close file
//! that is then memory-mapped (the `TarImage` approach). A multi-GiB layer
//! therefore needs neither one giant allocation nor resident memory, and the
//! OS removes the file even when the process exits without unloading it.

use std::fs::File;
use std::io::{BufWriter, Read, Write};

use anyhow::{anyhow, bail, Context, Result};
use memmap2::Mmap;

use crate::core::common::error::Failure;

/// Largest decoded layer kept on the heap.
pub(super) const IN_MEMORY_LIMIT: usize = 16 * 1024 * 1024;
const SPILL_BUFFER: usize = 1024 * 1024;

pub(super) enum LayerBytes {
    /// `len` bytes of the archive at `offset`.
    Raw {
        offset: u64,
        len: usize,
    },
    Decoded(Vec<u8>),
    Spilled {
        map: Mmap,
        _file: File,
    },
}

impl std::fmt::Debug for LayerBytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raw { offset, len } => formatter
                .debug_struct("Raw")
                .field("offset", offset)
                .field("len", len)
                .finish(),
            Self::Decoded(bytes) => formatter
                .debug_tuple("Decoded")
                .field(&bytes.len())
                .finish(),
            Self::Spilled { map, .. } => {
                formatter.debug_tuple("Spilled").field(&map.len()).finish()
            }
        }
    }
}

impl LayerBytes {
    pub(super) fn slice<'a>(&'a self, outer: &'a [u8]) -> Result<&'a [u8]> {
        match self {
            Self::Raw { offset, len } => usize::try_from(*offset)
                .ok()
                .and_then(|start| outer.get(start..start.checked_add(*len)?))
                .ok_or_else(|| anyhow!(Failure::corrupt("layer blob out of range"))),
            Self::Decoded(bytes) => Ok(bytes),
            Self::Spilled { map, .. } => Ok(map),
        }
    }

    pub(super) fn len(&self) -> u64 {
        match self {
            Self::Raw { len, .. } => *len as u64,
            Self::Decoded(bytes) => bytes.len() as u64,
            Self::Spilled { map, .. } => map.len() as u64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Compression {
    None,
    Gzip,
    Zstd,
}

pub(super) fn detect_compression(media_type: &str, raw: &[u8]) -> Compression {
    let media_type = media_type.to_ascii_lowercase();
    if media_type.contains("gzip") {
        return Compression::Gzip;
    }
    if media_type.contains("zstd") {
        return Compression::Zstd;
    }
    if gzipf::check_signature(raw) {
        return Compression::Gzip;
    }
    if raw.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Compression::Zstd;
    }
    Compression::None
}

/// Decode a compressed layer blob into at most `limit` bytes.
pub(super) fn decode(
    raw: &[u8],
    compression: Compression,
    limit: u64,
    in_memory_limit: usize,
) -> Result<LayerBytes> {
    match compression {
        Compression::None => bail!("layer is not compressed"),
        Compression::Gzip => {
            let mut options = gzipf::Options::default();
            options.max_uncompressed_bytes = limit;
            options.max_compressed_bytes = raw.len() as u64;
            // No Read::take: reaching the output limit must fail, never
            // masquerade as EOF before later members or their trailers have
            // been checked. gzipf enforces `limit` itself.
            let decoder = gzipf::GzipDecoder::with_options(raw, options);
            collect(decoder, limit, in_memory_limit).context("gunzip layer")
        }
        Compression::Zstd => {
            let decoder = zstd::stream::Decoder::new(raw).context("zstd init")?;
            // One byte past the limit tells an oversized layer from one that
            // ends exactly at it.
            collect(
                decoder.take(limit.saturating_add(1)),
                limit,
                in_memory_limit,
            )
            .context("zstd decode layer")
        }
    }
}

/// Drain `reader` to its end: on the heap while the output fits
/// `in_memory_limit`, otherwise into a mapped delete-on-close file.
fn collect(mut reader: impl Read, limit: u64, in_memory_limit: usize) -> Result<LayerBytes> {
    let exceeds_limit = || {
        anyhow!(Failure::resource_limit(format!(
            "decoded layer exceeds {limit} bytes"
        )))
    };
    let mut head = Vec::new();
    let head_limit = u64::try_from(in_memory_limit)?.saturating_add(1);
    // Stopping one byte past the heap budget proves the output does not fit
    // without consuming the decoder's end, which the spill path still reads.
    (&mut reader).take(head_limit).read_to_end(&mut head)?;
    if head.len() <= in_memory_limit {
        if head.len() as u64 > limit {
            return Err(exceeds_limit());
        }
        return Ok(LayerBytes::Decoded(head));
    }
    let mut file = tempfile::tempfile().context("create temporary file for a decoded layer")?;
    let mut writer = BufWriter::with_capacity(SPILL_BUFFER, &mut file);
    writer.write_all(&head)?;
    let head_length = head.len() as u64;
    drop(head);
    let total = head_length + std::io::copy(&mut reader, &mut writer)?;
    writer.flush()?;
    drop(writer);
    if total > limit {
        return Err(exceeds_limit());
    }
    // SAFETY: the file is private to this process (anonymous, exclusive
    // share mode) and never written again after this point.
    let map = unsafe { Mmap::map(&file) }.context("map decoded layer")?;
    Ok(LayerBytes::Spilled { map, _file: file })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn pattern(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index % 251) as u8).collect()
    }

    #[test]
    fn small_layers_stay_on_the_heap_and_large_ones_spill_to_a_mapped_file() {
        let data = pattern(10_000);
        let compressed = gzip(&data);
        let small = decode(&compressed, Compression::Gzip, 1 << 20, 10_000).unwrap();
        assert!(matches!(small, LayerBytes::Decoded(_)));
        assert_eq!(small.slice(&[]).unwrap(), &data[..]);

        let spilled = decode(&compressed, Compression::Gzip, 1 << 20, 9_999).unwrap();
        assert!(matches!(spilled, LayerBytes::Spilled { .. }));
        assert_eq!(spilled.len(), data.len() as u64);
        assert_eq!(spilled.slice(&[]).unwrap(), &data[..]);

        let zstd = zstd::stream::encode_all(&data[..], 3).unwrap();
        let spilled = decode(&zstd, Compression::Zstd, 1 << 20, 1_000).unwrap();
        assert!(matches!(spilled, LayerBytes::Spilled { .. }));
        assert_eq!(spilled.slice(&[]).unwrap(), &data[..]);
    }

    #[test]
    fn output_limit_fails_on_both_paths() {
        let data = pattern(10_000);
        let zstd = zstd::stream::encode_all(&data[..], 3).unwrap();
        assert!(decode(&zstd, Compression::Zstd, 10_000, 1 << 20).is_ok());
        for in_memory_limit in [1 << 20, 100] {
            let error = decode(&zstd, Compression::Zstd, 9_999, in_memory_limit);
            assert!(
                error.is_err(),
                "limit ignored with heap budget {in_memory_limit}"
            );
        }
        let compressed = gzip(&data);
        for in_memory_limit in [1 << 20, 100] {
            assert!(decode(&compressed, Compression::Gzip, 9_999, in_memory_limit).is_err());
        }
    }

    #[test]
    fn spilled_gzip_still_checks_the_trailer() {
        let mut compressed = gzip(&pattern(10_000));
        let crc = compressed.len() - 8;
        compressed[crc] ^= 1;
        let error = decode(&compressed, Compression::Gzip, 1 << 20, 100).unwrap_err();
        assert!(format!("{error:#}").contains("CRC"));
    }

    #[test]
    fn raw_layer_slices_are_bounds_checked() {
        let outer = pattern(100);
        let raw = LayerBytes::Raw {
            offset: 10,
            len: 20,
        };
        assert_eq!(raw.slice(&outer).unwrap(), &outer[10..30]);
        let outside = LayerBytes::Raw {
            offset: 90,
            len: 20,
        };
        assert!(outside.slice(&outer).is_err());
    }
}
