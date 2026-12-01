//! Checked L1/L2 translation, logical holes, DEFLATE and sector reads.
//!
//! A read is planned cluster by cluster from L2 slices cached whole, then
//! carried out in pieces: data clusters stored one after another are read with
//! one call, adjacent unallocated clusters of a differential image read their
//! backing range at once, and compressed clusters the read covers whole are
//! decoded straight into it, streams stored back to back fetched together.
//! Only a compressed cluster read in part goes through the decoded cache.
use crate::{header::check_range, Error, Qcow2, Result};
use byteorder::{BigEndian, ByteOrder};
use flate2::{Decompress, FlushDecompress, Status};
use positioned_io::{ReadAt, Size};
use rayon::prelude::*;
use std::{
    cell::Cell,
    cmp::min,
    io::{self, Read, Seek, SeekFrom},
    sync::Arc,
};

const OFFSET: u64 = 0x00ff_ffff_ffff_fe00;
/// Bytes of an L2 table read and cached at a time.
pub(crate) const L2_SLICE_BYTES: u64 = 64 * 1024;
/// Upper bound on one read of back-to-back compressed clusters, unless one
/// cluster alone is larger.
const MAX_COMPRESSED_READ: u64 = 2 * 1024 * 1024;
/// `read_at` requests at least this large run in up to [`MAX_JOBS`] jobs.
const PARALLEL_MIN_BYTES: usize = 2 * 1024 * 1024;
const MAX_JOBS: usize = 4;

thread_local! {
    /// This thread's raw DEFLATE inflater, reset for every cluster. A new
    /// inflater allocates its state and window (one block of about 45 KiB
    /// with the zlib-rs backend), and with many threads decoding clusters
    /// those allocations queue on the process heap.
    static INFLATER: Cell<Option<Decompress>> = const { Cell::new(None) };
    /// This thread's buffer for the stored bytes of compressed clusters.
    static STORED: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

/// Run `operation` with this thread's buffer for stored compressed bytes,
/// kept for the next read up to [`MAX_COMPRESSED_READ`]. The buffer is out of
/// its cell meanwhile, so a nested read on the same thread allocates its own.
fn with_stored<T>(operation: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    let mut stored = STORED.with(Cell::take);
    let result = operation(&mut stored);
    if stored.capacity() as u64 <= MAX_COMPRESSED_READ {
        STORED.with(|cell| cell.set(stored));
    }
    result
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

enum Entry {
    Empty,
    Zero,
    Standard(u64),
    Compressed { position: u64, size: usize },
}

/// How one contiguous piece of a read is filled.
enum Piece {
    Zero,
    /// The backing file's bytes at the same guest offset, zeroes past its end.
    Backing,
    /// Plain data stored from `host`.
    Stored {
        host: u64,
    },
    /// Part of one legacy-encrypted data cluster.
    Encrypted {
        host: u64,
        cluster: u64,
        offset: u64,
    },
    /// A whole compressed cluster.
    Compressed {
        position: u64,
        size: usize,
    },
    /// Part of a compressed cluster, from `offset`, through the decoded cache.
    CompressedPart {
        cluster: u64,
        position: u64,
        size: usize,
        offset: u64,
    },
}

struct Planned {
    piece: Piece,
    guest: u64,
    len: usize,
}

impl<I: ReadAt> Qcow2<I> {
    fn entry(&self, guest: u64) -> Result<Entry> {
        let cluster = guest / self.cluster_size();
        let l1_index = cluster / self.header.l2_entries();
        let l1_offset = usize::try_from(l1_index * 8)
            .map_err(|_| Error::FileFormat("L1 index overflow".into()))?;
        let bytes = self
            .l1
            .get(l1_offset..l1_offset + 8)
            .ok_or_else(|| Error::FileFormat("L1 index out of bounds".into()))?;
        let l1_entry = BigEndian::read_u64(bytes);
        let table = if self.header.version == 1 {
            if l1_entry & (1 << 63) != 0 {
                return Err(Error::FileFormat("compressed L1 table".into()));
            }
            l1_entry
        } else {
            if l1_entry & !(OFFSET | (1 << 63)) != 0 {
                return Err(Error::FileFormat("reserved L1 bits".into()));
            }
            l1_entry & OFFSET
        };
        if table == 0 {
            return Ok(Entry::Empty);
        }
        if table % self.cluster_size() != 0 || table < self.cluster_size() {
            return Err(Error::FileFormat(
                "unaligned or header-overlapping L2 table".into(),
            ));
        }
        check_range(
            table,
            self.header.l2_entries() * 8,
            self.source_size,
            "L2 table",
        )?;
        let entry = self.l2_entry(table, cluster % self.header.l2_entries())?;
        let compressed_bit = if self.header.version == 1 {
            1 << 63
        } else {
            1 << 62
        };
        if entry & compressed_bit != 0 {
            if self.header.encryption != 0 {
                return Err(Error::UnsupportedFeature(
                    "simultaneous encryption and compression".into(),
                ));
            }
            if self.header.version != 1 && entry & (1 << 63) != 0 {
                return Err(Error::FileFormat("copied bit on compressed cluster".into()));
            }
            let shift = if self.header.version == 1 {
                63 - self.header.cluster_bits
            } else {
                70 - self.header.cluster_bits
            };
            let descriptor = entry & !compressed_bit;
            let position = descriptor & ((1u64 << shift) - 1);
            let size = if self.header.version == 1 {
                descriptor >> shift
            } else {
                ((descriptor >> shift) + 1) * 512 - (position & 511)
            };
            if position < self.cluster_size() || size == 0 || size > self.cluster_size() * 2 {
                return Err(Error::FileFormat("invalid compressed descriptor".into()));
            }
            // QEMU may omit trailing sector padding at physical EOF. Decode the
            // available bytes and still require a complete stream and cluster.
            let size = if self.header.version != 1 {
                self.source_size
                    .map_or(size, |length| size.min(length.saturating_sub(position)))
            } else {
                size
            };
            check_range(position, size, self.source_size, "compressed cluster")?;
            if size == 0 {
                return Err(Error::FileFormat("compressed cluster beyond EOF".into()));
            }
            return Ok(Entry::Compressed {
                position,
                size: size as usize,
            });
        }
        let position = if self.header.version == 1 {
            entry
        } else {
            let zero_bit = if self.header.version == 3 { 1 } else { 0 };
            if entry & !(OFFSET | (1 << 63) | zero_bit) != 0 {
                return Err(Error::FileFormat("reserved L2 bits".into()));
            }
            let position = entry & OFFSET;
            if entry & zero_bit != 0 {
                if position != 0
                    && (!position.is_multiple_of(self.cluster_size())
                        || position < self.cluster_size())
                {
                    return Err(Error::FileFormat("invalid allocated zero cluster".into()));
                }
                if position != 0 {
                    check_range(position, 1, self.source_size, "allocated zero cluster")?;
                }
                return Ok(Entry::Zero);
            }
            position
        };
        if position == 0 {
            return Ok(Entry::Empty);
        }
        if position % self.cluster_size() != 0 || position < self.cluster_size() {
            return Err(Error::FileFormat(
                "unaligned or header-overlapping data cluster".into(),
            ));
        }
        Ok(Entry::Standard(position))
    }

    /// Entry `index` of the L2 table at `table`, which lies inside the source,
    /// read with its slice of the table into the slice cache.
    fn l2_entry(&self, table: u64, index: u64) -> Result<u64> {
        let slice_bytes = (self.header.l2_entries() * 8).min(L2_SLICE_BYTES);
        let within = index * 8;
        let slice = table + within / slice_bytes * slice_bytes;
        let cached = self.l2_cache.lock()?.get(&slice).cloned();
        let bytes = match cached {
            Some(bytes) => bytes,
            None => {
                let mut bytes = vec![0; slice_bytes as usize];
                self.io.read_exact_at(slice, &mut bytes)?;
                let bytes: Arc<[u8]> = bytes.into();
                self.l2_cache.lock()?.put(slice, Arc::clone(&bytes));
                bytes
            }
        };
        let at = (within % slice_bytes) as usize;
        Ok(BigEndian::read_u64(&bytes[at..at + 8]))
    }

    fn compressed(&self, guest_cluster: u64, position: u64, size: usize) -> Result<Arc<Vec<u8>>> {
        // Guest identity keeps the cache correct even for shared host clusters.
        if let Some(bytes) = self.decoded_cache.lock()?.get(&guest_cluster) {
            return Ok(Arc::clone(bytes));
        }
        let mut output = vec![0; self.cluster_size() as usize];
        with_stored(|input| {
            grow(input, size);
            self.io.read_exact_at(position, &mut input[..size])?;
            inflate_cluster(&input[..size], &mut output)
        })?;
        let output = Arc::new(output);
        self.decoded_cache
            .lock()?
            .put(guest_cluster, Arc::clone(&output));
        Ok(output)
    }

    /// The bytes a read at `position` returns into a buffer of `length`.
    fn readable(&self, position: u64, length: usize) -> Result<usize> {
        if self.header.encryption != 0 && self.key.is_none() {
            return Err(Error::KeyRequired);
        }
        if position >= self.guest_size() {
            return Ok(0);
        }
        Ok(min(length as u64, self.guest_size() - position) as usize)
    }

    pub(crate) fn guest_read(
        &self,
        position: u64,
        buffer: &mut [u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<usize> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let length = self.readable(position, buffer.len())?;
        self.read_pieces(position, &mut buffer[..length], cancelled)?;
        Ok(length)
    }
}

impl<I: ReadAt + Sync> Qcow2<I> {
    /// Read logical bytes; reads of 2 MiB and more run in up to four parallel
    /// jobs split at cluster boundaries.
    pub(crate) fn parallel_read(&self, position: u64, buffer: &mut [u8]) -> Result<usize> {
        let length = self.readable(position, buffer.len())?;
        let buffer = &mut buffer[..length];
        let never = || false;
        if length < PARALLEL_MIN_BYTES {
            self.read_pieces(position, buffer, &never)?;
            return Ok(length);
        }
        let cluster = self.cluster_size() as usize;
        let head = ((cluster - (position % cluster as u64) as usize) % cluster).min(length);
        let (first, body) = buffer.split_at_mut(head);
        self.read_pieces(position, first, &never)?;
        let jobs = rayon::current_num_threads().clamp(1, MAX_JOBS);
        let job = body
            .len()
            .div_ceil(jobs)
            .next_multiple_of(cluster)
            .max(cluster);
        let body_start = position + head as u64;
        body.par_chunks_mut(job)
            .enumerate()
            .try_for_each(|(index, part)| {
                let never = || false;
                self.read_pieces(body_start + (index * job) as u64, part, &never)
            })?;
        Ok(length)
    }
}

impl<I: ReadAt> Qcow2<I> {
    /// Plan the clusters `buffer` covers from `position`, merging neighbours one
    /// operation serves.
    fn plan(&self, position: u64, length: usize) -> Result<Vec<Planned>> {
        let cluster_size = self.cluster_size();
        let encrypted = self.key.is_some() && self.header.encryption == 1;
        let mut pieces: Vec<Planned> = Vec::new();
        let mut done = 0;
        while done < length {
            let guest = position + done as u64;
            let offset = guest % cluster_size;
            let cluster = guest - offset;
            let count = min((length - done) as u64, cluster_size - offset) as usize;
            let piece = match self.entry(guest)? {
                Entry::Zero => Piece::Zero,
                Entry::Empty if self.header.backing_name.is_some() => Piece::Backing,
                Entry::Empty => Piece::Zero,
                Entry::Standard(host) if encrypted => Piece::Encrypted {
                    host,
                    cluster,
                    offset,
                },
                Entry::Standard(host) => Piece::Stored {
                    host: host + offset,
                },
                Entry::Compressed { position, size } if count as u64 == cluster_size => {
                    Piece::Compressed { position, size }
                }
                Entry::Compressed { position, size } => Piece::CompressedPart {
                    cluster,
                    position,
                    size,
                    offset,
                },
            };
            let merged = match (pieces.last_mut(), &piece) {
                (Some(last), Piece::Zero) if matches!(last.piece, Piece::Zero) => Some(last),
                (Some(last), Piece::Backing) if matches!(last.piece, Piece::Backing) => Some(last),
                (Some(last), Piece::Stored { host }) => match last.piece {
                    Piece::Stored { host: start } if start + last.len as u64 == *host => Some(last),
                    _ => None,
                },
                _ => None,
            };
            match merged {
                Some(last) => last.len += count,
                None => pieces.push(Planned {
                    piece,
                    guest,
                    len: count,
                }),
            }
            done += count;
        }
        Ok(pieces)
    }

    /// Fill `buffer`, which lies inside the guest, from `position`.
    fn read_pieces(
        &self,
        position: u64,
        buffer: &mut [u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let mut rest = buffer;
        let mut whole = Vec::new();
        for planned in self.plan(position, rest.len())? {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let (output, tail) = std::mem::take(&mut rest).split_at_mut(planned.len);
            rest = tail;
            match planned.piece {
                Piece::Zero => output.fill(0),
                Piece::Backing => {
                    let parent = self.backing.as_ref().ok_or(Error::MissingBacking)?;
                    let parent_size = self.backing_size.ok_or(Error::MissingBacking)?;
                    let available = min(
                        output.len() as u64,
                        parent_size.saturating_sub(planned.guest),
                    ) as usize;
                    parent.read_exact_at(planned.guest, &mut output[..available])?;
                    output[available..].fill(0);
                }
                Piece::Stored { host } => {
                    check_range(
                        host,
                        output.len() as u64,
                        self.source_size,
                        "allocated data",
                    )?;
                    self.io.read_exact_at(host, output)?;
                }
                Piece::Encrypted {
                    host,
                    cluster,
                    offset,
                } => {
                    let key = self.key.as_ref().ok_or(Error::KeyRequired)?;
                    // Read only complete sectors covering the request, so
                    // random reads don't need a whole-cluster allocation.
                    let sector_start = offset / 512 * 512;
                    let sector_end = crate::int::div_ceil(offset + output.len() as u64, 512) * 512;
                    let mut bytes =
                        zeroize::Zeroizing::new(vec![0; (sector_end - sector_start) as usize]);
                    check_range(host, sector_end, self.source_size, "encrypted data")?;
                    self.io.read_exact_at(host + sector_start, &mut bytes)?;
                    key.decrypt(cluster + sector_start, &mut bytes)?;
                    let start = (offset - sector_start) as usize;
                    output.copy_from_slice(&bytes[start..start + output.len()]);
                }
                Piece::Compressed { position, size } => whole.push((position, size, output)),
                Piece::CompressedPart {
                    cluster,
                    position,
                    size,
                    offset,
                } => {
                    let bytes = self.compressed(cluster, position, size)?;
                    output.copy_from_slice(&bytes[offset as usize..offset as usize + output.len()]);
                }
            }
            if cancelled() {
                return Err(Error::Cancelled);
            }
        }
        self.decode_whole(&mut whole, cancelled)
    }

    /// Decode whole compressed clusters straight into their place in the read,
    /// fetching streams stored back to back with one read.
    fn decode_whole(
        &self,
        clusters: &mut [(u64, usize, &mut [u8])],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        if clusters.is_empty() {
            return Ok(());
        }
        with_stored(|stored| self.decode_whole_with(clusters, cancelled, stored))
    }

    /// [`Self::decode_whole`] with the buffer for the stored bytes.
    fn decode_whole_with(
        &self,
        clusters: &mut [(u64, usize, &mut [u8])],
        cancelled: &dyn Fn() -> bool,
        stored: &mut Vec<u8>,
    ) -> Result<()> {
        let mut start = 0;
        while start < clusters.len() {
            let first = clusters[start].0;
            let mut span_end = first + clusters[start].1 as u64;
            let mut end = start + 1;
            while let Some((position, size, _)) = clusters.get(end) {
                let next_end = span_end.max(position + *size as u64);
                if *position < first
                    || *position > span_end
                    || next_end - first > MAX_COMPRESSED_READ
                {
                    break;
                }
                span_end = next_end;
                end += 1;
            }
            let span = (span_end - first) as usize;
            grow(stored, span);
            self.io.read_exact_at(first, &mut stored[..span])?;
            for (position, size, output) in &mut clusters[start..end] {
                let relative = (*position - first) as usize;
                inflate_cluster(&stored[relative..relative + *size], output)?;
                if cancelled() {
                    return Err(Error::Cancelled);
                }
            }
            start = end;
        }
        Ok(())
    }
}

/// Inflate one raw DEFLATE cluster into `output`, exactly one cluster long. The
/// stream must end there: a cluster that fills before the stream ends is probed
/// for one more byte, which marks it oversized.
fn inflate_cluster(input: &[u8], output: &mut [u8]) -> Result<()> {
    // QCOW uses raw DEFLATE with QEMU's 12-bit window, no zlib wrapper.
    let mut decoder = match INFLATER.with(Cell::take) {
        Some(mut decoder) => {
            decoder.reset(false);
            decoder
        }
        None => Decompress::new(false),
    };
    let result = inflate_cluster_with(&mut decoder, input, output);
    INFLATER.with(|cell| cell.set(Some(decoder)));
    result
}

/// [`inflate_cluster`] with a freshly reset raw DEFLATE `decoder`.
fn inflate_cluster_with(decoder: &mut Decompress, input: &[u8], output: &mut [u8]) -> Result<()> {
    let invalid = |error: flate2::DecompressError| {
        Error::FileFormat(format!("invalid DEFLATE cluster: {error}"))
    };
    let incomplete = || Error::FileFormat("incomplete or oversized DEFLATE cluster".into());
    let status = decoder
        .decompress(input, output, FlushDecompress::Finish)
        .map_err(invalid)?;
    if decoder.total_out() != output.len() as u64 {
        return Err(incomplete());
    }
    if status != Status::StreamEnd {
        let consumed = (decoder.total_in() as usize).min(input.len());
        let mut probe = [0u8; 1];
        let status = decoder
            .decompress(&input[consumed..], &mut probe, FlushDecompress::Finish)
            .map_err(invalid)?;
        if status != Status::StreamEnd || decoder.total_out() != output.len() as u64 {
            return Err(incomplete());
        }
    }
    Ok(())
}

/// Logical disk cursor. Positioned reads leave its sequential offset unchanged.
pub struct Reader<'a, I: ReadAt> {
    image: &'a Qcow2<I>,
    position: u64,
}
impl<'a, I: ReadAt> Reader<'a, I> {
    pub(crate) fn new(image: &'a Qcow2<I>) -> Self {
        Self { image, position: 0 }
    }
    /// Current sequential offset.
    pub fn position(&self) -> u64 {
        self.position
    }
}
impl<I: ReadAt + Sync> ReadAt for Reader<'_, I> {
    fn read_at(&self, position: u64, buffer: &mut [u8]) -> io::Result<usize> {
        self.image.read_at(position, buffer).map_err(Into::into)
    }
}
impl<I: ReadAt> Size for Reader<'_, I> {
    fn size(&self) -> io::Result<Option<u64>> {
        Ok(Some(self.image.guest_size()))
    }
}
impl<I: ReadAt + Sync> Read for Reader<'_, I> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.image.read_at(self.position, buffer)?;
        self.position += count as u64;
        Ok(count)
    }
}
impl<I: ReadAt> Seek for Reader<'_, I> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        let position = match offset {
            SeekFrom::Start(position) => position as i128,
            SeekFrom::Current(delta) => self.position as i128 + delta as i128,
            SeekFrom::End(delta) => self.image.guest_size() as i128 + delta as i128,
        };
        if !(0..=i64::MAX as i128).contains(&position) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "QCOW seek outside supported range",
            ));
        }
        self.position = position as u64;
        Ok(self.position)
    }
}
