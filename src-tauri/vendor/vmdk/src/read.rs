//! The read path — resolving a virtual offset to physical bytes and implementing
//! `Read`/`Seek` over the decoded virtual sector stream. Sparse grains read as zeros,
//! streamOptimized grains are zlib-decompressed, and (in recovery mode) damaged
//! pointers resolve through the redundant grain directory (see `recovery.rs`).

use std::cell::Cell;
use std::io::{self, Read, Seek, SeekFrom};

use flate2::Decompress;

use crate::header::SECTOR_SIZE;
use crate::{bytes, diag, sesparse, FormatState, VmdkReader};

/// Largest grain buffer a thread keeps between reads.
const MAX_KEPT_GRAIN_BUFFER: usize = 1024 * 1024;

thread_local! {
    /// This thread's zlib inflater, reset for every grain. A new inflater
    /// allocates its state and 32 KiB window (one block of about 45 KiB with
    /// the zlib-rs backend), and with many threads decoding grains those
    /// allocations queue on the process heap.
    static INFLATER: Cell<Option<Decompress>> = const { Cell::new(None) };
    /// This thread's buffers for compressed grains.
    static GRAIN_BUFFERS: Cell<GrainBuffers> = const {
        Cell::new(GrainBuffers {
            stored: Vec::new(),
            page: Vec::new(),
        })
    };
}

/// Buffers a thread keeps between compressed-grain reads, each up to
/// [`MAX_KEPT_GRAIN_BUFFER`].
#[derive(Default)]
struct GrainBuffers {
    /// A grain's compressed bytes.
    stored: Vec<u8>,
    /// A decoded grain that a read covers only in part.
    page: Vec<u8>,
}

/// Make `buffer` at least `len` bytes long, growing its capacity to exactly
/// `len` so that a buffer at the keep limit is not dropped for an amortised
/// overshoot.
fn grow(buffer: &mut Vec<u8>, len: usize) {
    if buffer.len() < len {
        buffer.reserve_exact(len - buffer.len());
        buffer.resize(len, 0);
    }
}

/// Where the bytes for a virtual offset live.
pub(crate) enum GrainLookup {
    /// Grain is not allocated — fill output with zeros.
    Sparse,
    /// Grain is uncompressed; data begins at this file byte offset.
    FileOffset(u64),
    /// Grain is zlib-compressed (streamOptimized); `data_offset` is the first
    /// byte of compressed payload (after the 12-byte `GrainMarker` header),
    /// `data_size` is the compressed length, and `offset_in_grain` is where
    /// to start reading within the decompressed grain.
    Compressed {
        data_offset: u64,
        data_size: u32,
        offset_in_grain: u64,
    },
}

impl<R: Read + Seek> VmdkReader<R> {
    /// Grain size in bytes for the sparse/seSparse read path (0 for flat, which is
    /// handled before this is reached on the read path).
    pub(crate) fn sparse_grain_size_bytes(&self) -> u64 {
        match &self.fmt {
            FormatState::Sparse {
                grain_size_bytes, ..
            }
            | FormatState::SeSparse {
                grain_size_bytes, ..
            } => *grain_size_bytes,
            FormatState::Flat => 0,
        }
    }

    /// Resolve `virtual_offset` to a [`GrainLookup`] describing where to find the data.
    pub(crate) fn grain_location(&mut self, virtual_offset: u64) -> io::Result<GrainLookup> {
        // seSparse uses nibble-typed, bit-rotated 8-byte grain entries — resolved separately.
        if matches!(self.fmt, FormatState::SeSparse { .. }) {
            return self.grain_location_sesparse(virtual_offset);
        }
        self.grain_location_sparse(virtual_offset)
    }

    /// Resolve a virtual offset for a seSparse (VMFS6) extent.
    fn grain_location_sesparse(&mut self, virtual_offset: u64) -> io::Result<GrainLookup> {
        let FormatState::SeSparse {
            grain_dir,
            grain_size_bytes,
            gt_offset_sectors,
            grains_offset_sectors,
        } = &self.fmt
        else {
            return Ok(GrainLookup::Sparse); // dispatched only for seSparse
        };
        {
            let grain_size_bytes = *grain_size_bytes;
            let grain_sectors = grain_size_bytes / SECTOR_SIZE;
            let grains_offset = *grains_offset_sectors;
            let gt_off = *gt_offset_sectors;
            let grain_idx = virtual_offset / grain_size_bytes;
            let offset_in_grain = virtual_offset % grain_size_bytes;
            let gd_idx = (grain_idx / sesparse::SE_GTES_PER_GT) as usize;
            let gte_idx = grain_idx % sesparse::SE_GTES_PER_GT;
            let gd_entry = grain_dir.get(gd_idx).copied().unwrap_or(0);

            let Some(gte) = self.se_read_gte(gd_entry, gt_off, gte_idx)? else {
                return Ok(GrainLookup::Sparse);
            };
            match gte & sesparse::SE_GTE_TYPE_MASK {
                // Unallocated: the whole entry must be zero (already handled by se_read_gte
                // for the GD level; a zero GTE here means a sparse grain within an allocated GT).
                0 if gte == 0 => Ok(GrainLookup::Sparse),
                sesparse::SE_GTE_TYPE_UNMAPPED | sesparse::SE_GTE_TYPE_ZERO => {
                    Ok(GrainLookup::Sparse)
                }
                sesparse::SE_GTE_TYPE_ALLOCATED => {
                    let grain_index = sesparse::se_gte_grain_index(gte);
                    let cluster_sector = grains_offset + grain_index * grain_sectors;
                    Ok(GrainLookup::FileOffset(
                        cluster_sector * SECTOR_SIZE + offset_in_grain,
                    ))
                }
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "seSparse grain entry has unsupported type nibble",
                )),
            }
        }
    }

    /// Resolve a virtual offset for a VMDK4 sparse / streamOptimized extent.
    fn grain_location_sparse(&mut self, virtual_offset: u64) -> io::Result<GrainLookup> {
        let (
            gd_idx,
            gt_sector,
            gte_idx,
            offset_in_grain,
            compressed,
            grain_size_bytes,
            num_gtes_per_gt,
        ) = {
            let FormatState::Sparse {
                grain_dir,
                grain_size_bytes,
                num_gtes_per_gt,
                compressed,
            } = &self.fmt
            else {
                return Ok(GrainLookup::Sparse); // Flat — not reached from Read::read
            };
            let grain_idx = virtual_offset / grain_size_bytes;
            let offset_in_grain = virtual_offset % grain_size_bytes;
            let gd_idx = (grain_idx / num_gtes_per_gt) as usize;
            let gte_idx = grain_idx % num_gtes_per_gt;
            let gt_sector = grain_dir.get(gd_idx).copied().unwrap_or(0);
            (
                gd_idx,
                gt_sector,
                gte_idx,
                offset_in_grain,
                *compressed,
                *grain_size_bytes,
                *num_gtes_per_gt,
            )
        };
        // Recovery mode: if the primary grain-table pointer is unusable, resolve it
        // through the redundant grain directory instead.
        let primary_gt_sector = gt_sector;
        let gt_sector = if self.rgd_fallback {
            self.resilient_gt_sector(gd_idx, gt_sector, num_gtes_per_gt)?
        } else {
            gt_sector
        };
        // The grain table was recovered when fallback swapped in a different (RGD) pointer.
        let mut from_rgd = self.rgd_fallback && gt_sector != primary_gt_sector && gt_sector != 0;
        if gt_sector == 0 {
            return Ok(GrainLookup::Sparse);
        }
        // Use cached GT if available; otherwise read from file and cache it.
        let gte = if let Some(gt) = self.gt_cache.get(&gt_sector) {
            gt.get(gte_idx as usize).copied().unwrap_or(0)
        } else {
            // Read the full GT (num_gtes_per_gt entries × 4 bytes) into the cache.
            let gt_byte_offset = u64::from(gt_sector) * SECTOR_SIZE;
            self.inner.seek(SeekFrom::Start(gt_byte_offset))?;
            let gt_size = num_gtes_per_gt as usize * 4;
            let mut gt_bytes = vec![0u8; gt_size];
            self.inner.read_exact(&mut gt_bytes)?;
            let gt: Vec<u32> = bytes::le_u32_table(&gt_bytes);
            let gte = gt.get(gte_idx as usize).copied().unwrap_or(0);
            self.gt_cache.insert(gt_sector, gt);
            gte
        };
        // Content-level recovery: the primary grain-table pointer was usable but this
        // entry is sparse — if the redundant grain table still holds the grain pointer,
        // the primary entry was lost to corruption, so recover it.
        let gte = if self.rgd_fallback && gte <= 1 {
            let rgd_gte = self.rgd_gte(gd_idx, gte_idx, num_gtes_per_gt)?;
            if rgd_gte > 1 {
                diag::entry_recovered(gd_idx, gte_idx);
                from_rgd = true;
                rgd_gte
            } else {
                gte
            }
        } else {
            gte
        };
        if gte <= 1 {
            diag::grain_resolved(virtual_offset, "sparse");
            return Ok(GrainLookup::Sparse); // sparse or explicitly-zeroed grain
        }
        if from_rgd {
            self.rgd_recovery_count += 1;
        }
        if compressed {
            // GrainMarker layout: u64 LBA (8 bytes) + u32 dataSize (4 bytes) + data.
            let marker_offset = u64::from(gte) * SECTOR_SIZE;
            let mut marker_hdr = [0u8; 12];
            self.read_exact_at(marker_offset, &mut marker_hdr)?;
            let data_size = u32::from_le_bytes(marker_hdr[8..12].try_into().expect("4 bytes"));
            // Cap data_size to prevent allocation amplification from crafted markers.
            // A legitimate compressed grain cannot expand to more than 64 KiB past the
            // raw grain size; 65536 bytes of headroom absorbs any real compressor overhead.
            let max_data = grain_size_bytes.saturating_add(65536);
            if u64::from(data_size) > max_data {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "compressed grain data_size {data_size} exceeds limit {max_data}: \
                         likely a crafted or corrupt VMDK"
                    ),
                ));
            }
            diag::grain_resolved(virtual_offset, "compressed");
            return Ok(GrainLookup::Compressed {
                data_offset: marker_offset + 12,
                data_size,
                offset_in_grain,
            });
        }
        diag::grain_resolved(virtual_offset, "file");
        Ok(GrainLookup::FileOffset(
            u64::from(gte) * SECTOR_SIZE + offset_in_grain,
        ))
    }

    /// Decompress a zlib-wrapped grain and copy the requested slice into `buf`.
    fn read_compressed_grain(
        &mut self,
        buf: &mut [u8],
        data_offset: u64,
        data_size: u32,
        offset_in_grain: u64,
    ) -> io::Result<usize> {
        let grain_len = usize::try_from(self.sparse_grain_size_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "grain size exceeds the address space",
            )
        })?;
        let mut buffers = GRAIN_BUFFERS.with(Cell::take);
        let read = self.read_compressed_grain_with(
            buf,
            (data_offset, data_size as usize),
            offset_in_grain,
            grain_len,
            &mut buffers,
        );
        for buffer in [&mut buffers.stored, &mut buffers.page] {
            if buffer.capacity() > MAX_KEPT_GRAIN_BUFFER {
                *buffer = Vec::new();
            }
        }
        GRAIN_BUFFERS.with(|cell| cell.set(buffers));
        read
    }

    /// [`Self::read_compressed_grain`] of the `(offset, size)` stored bytes
    /// with this thread's grain buffers.
    fn read_compressed_grain_with(
        &mut self,
        buf: &mut [u8],
        (data_offset, data_size): (u64, usize),
        offset_in_grain: u64,
        grain_len: usize,
        buffers: &mut GrainBuffers,
    ) -> io::Result<usize> {
        grow(&mut buffers.stored, data_size);
        let compressed = &mut buffers.stored[..data_size];
        self.read_exact_at(data_offset, compressed)?;

        // A read of the whole grain decodes straight into the caller's buffer.
        if offset_in_grain == 0 && buf.len() == grain_len {
            return inflate_grain(compressed, buf);
        }
        grow(&mut buffers.page, grain_len);
        let grain_data = &mut buffers.page[..grain_len];
        let decoded = inflate_grain(compressed, grain_data)?;

        let start = offset_in_grain as usize;
        let end = (start + buf.len()).min(decoded);
        let n = end.saturating_sub(start);
        if n > 0 {
            buf[..n].copy_from_slice(&grain_data[start..end]);
        }
        Ok(n)
    }
}

/// Inflate one grain's zlib stream into `grain` (exactly one grain long) with a
/// single `Finish` call, returning the decoded length. Bounded to one grain: a
/// legitimate grain decompresses to at most `grain.len()` bytes, so one more
/// byte of output marks a crafted decompression bomb, refused before the
/// expansion is materialised. A stream that ends early decodes short, as when
/// it was read to its end.
fn inflate_grain(compressed: &[u8], grain: &mut [u8]) -> io::Result<usize> {
    let mut inflater = match INFLATER.with(Cell::take) {
        Some(mut inflater) => {
            inflater.reset(true);
            inflater
        }
        None => Decompress::new(true),
    };
    let decoded = inflate_grain_with(&mut inflater, compressed, grain);
    INFLATER.with(|cell| cell.set(Some(inflater)));
    decoded
}

/// [`inflate_grain`] with a freshly reset `inflater`.
fn inflate_grain_with(
    inflater: &mut Decompress,
    compressed: &[u8],
    grain: &mut [u8],
) -> io::Result<usize> {
    use flate2::{FlushDecompress, Status};

    let corrupt =
        |error: flate2::DecompressError| io::Error::new(io::ErrorKind::InvalidInput, error);
    let status = inflater
        .decompress(compressed, grain, FlushDecompress::Finish)
        .map_err(corrupt)?;
    let decoded = inflater.total_out() as usize;
    if status == Status::StreamEnd || decoded < grain.len() {
        return Ok(decoded);
    }
    let consumed = (inflater.total_in() as usize).min(compressed.len());
    let mut probe = [0u8; 1];
    inflater
        .decompress(&compressed[consumed..], &mut probe, FlushDecompress::Finish)
        .map_err(corrupt)?;
    if inflater.total_out() as usize > decoded {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "compressed grain decompresses beyond its grain size (possible decompression bomb)",
        ));
    }
    Ok(decoded)
}

impl<R: Read + Seek> Read for VmdkReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.virtual_disk_size || buf.is_empty() {
            return Ok(0);
        }
        let remaining_virtual = (self.virtual_disk_size - self.pos) as usize;

        // Flat: direct pass-through to the inner reader at the current position.
        if matches!(self.fmt, FormatState::Flat) {
            let to_read = buf.len().min(remaining_virtual);
            self.inner.seek(SeekFrom::Start(self.pos))?;
            let n = self.inner.read(&mut buf[..to_read])?;
            self.pos += n as u64;
            return Ok(n);
        }

        // Sparse / StreamOptimized / SeSparse: clamp at grain boundary then do GTE lookup.
        let grain_size_bytes = self.sparse_grain_size_bytes();
        let remaining_in_grain = (grain_size_bytes - (self.pos % grain_size_bytes)) as usize;
        let to_read = buf.len().min(remaining_virtual).min(remaining_in_grain);

        let location = self.grain_location(self.pos)?;
        let n = match location {
            GrainLookup::Sparse => {
                buf[..to_read].fill(0);
                to_read
            }
            GrainLookup::FileOffset(file_off) => {
                // Grains stored one after another are read with one call. In
                // recovery mode every grain resolves on its own, so that each
                // recovery is counted once.
                let limit = buf.len().min(remaining_virtual);
                let mut run = to_read;
                while !self.rgd_fallback && run < limit {
                    match self.grain_location(self.pos + run as u64)? {
                        GrainLookup::FileOffset(next) if next == file_off + run as u64 => {
                            run += (grain_size_bytes as usize).min(limit - run);
                        }
                        _ => break,
                    }
                }
                self.inner.seek(SeekFrom::Start(file_off))?;
                self.inner.read(&mut buf[..run])?
            }
            GrainLookup::Compressed {
                data_offset,
                data_size,
                offset_in_grain,
            } => self.read_compressed_grain(
                &mut buf[..to_read],
                data_offset,
                data_size,
                offset_in_grain,
            )?,
        };

        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for VmdkReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new_pos = match pos {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::Current(n) => self.pos as i64 + n,
            SeekFrom::End(n) => self.virtual_disk_size as i64 + n,
        };
        if new_pos < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = new_pos as u64;
        Ok(self.pos)
    }
}
