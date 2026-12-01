//! On-demand reads of one DMG partition.
//!
//! [`PartitionReader`] answers positioned reads from the partition's block map
//! instead of decompressing the partition up front. Stored runs are read
//! straight into the caller's buffer; compressed runs that a read covers whole
//! are decoded straight into it, several at a time for large reads, and a run
//! read only in part is decoded once into a small cache of decoded runs. Reads
//! take `&self`, so several threads can read one partition at once.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(feature = "parallel")]
use rayon::prelude::*;

use crate::error::{DppError, Result};
use crate::format::{BlockRun, BlockType, KolyHeader, PartitionEntry};
use crate::reader::{DmgReader, DmgReaderOptions, decode_exact, decode_lzfse_exact};

const SECTOR_SIZE: u64 = 512;

/// Largest decoded or stored size of one compressed run. Apple's tools write
/// runs of a few MiB at most; a larger one is malformed and would otherwise
/// become one huge allocation per read.
const MAX_COMPRESSED_RUN: u64 = 256 * 1024 * 1024;

/// Bytes of decoded runs kept for reads that need only part of a run. The
/// most recent run stays even when it alone is larger.
const CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Upper bound on the decoded runs the cache holds.
const CACHE_ENTRIES: usize = 1024;

/// Upper bound on one read of the stored bytes of back-to-back compressed runs,
/// unless a single run is larger.
const MAX_STORED_READ: u64 = 2 * 1024 * 1024;

/// Reads covering at least this many bytes of whole compressed runs decode
/// them in up to four parallel jobs.
#[cfg(feature = "parallel")]
const PARALLEL_MIN_BYTES: usize = 2 * 1024 * 1024;

thread_local! {
    /// This thread's zlib inflater, reset for every run. A new inflater
    /// allocates its state and 32 KiB window (one block of about 45 KiB with
    /// the zlib-rs backend), and with many threads decoding runs those
    /// allocations queue on the process heap.
    static INFLATER: Cell<Option<flate2::Decompress>> = const { Cell::new(None) };
    /// This thread's buffer for the stored bytes of compressed runs.
    static STORED: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

/// Run `operation` with this thread's buffer for stored bytes, kept for the
/// next read up to [`MAX_STORED_READ`]. The buffer is out of its cell
/// meanwhile, so a nested read on the same thread allocates its own.
fn with_stored<T>(operation: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    let mut stored = STORED.with(Cell::take);
    let result = operation(&mut stored);
    if stored.capacity() as u64 <= MAX_STORED_READ {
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

/// Positioned reads over the bytes of a DMG file, through `&self`.
pub trait ReadAt {
    /// Read into `buf` from `offset` and return the bytes read: fewer than
    /// requested only at the end of the source.
    ///
    /// # Errors
    /// The source's I/O errors.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Length of the source in bytes.
    fn size(&self) -> u64;
}

impl ReadAt for [u8] {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let available = usize::try_from(offset)
            .ok()
            .and_then(|start| self.get(start..))
            .unwrap_or_default();
        let count = available.len().min(buf.len());
        buf[..count].copy_from_slice(&available[..count]);
        Ok(count)
    }

    fn size(&self) -> u64 {
        self.len() as u64
    }
}

impl ReadAt for Vec<u8> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.as_slice().read_at(offset, buf)
    }

    fn size(&self) -> u64 {
        self.len() as u64
    }
}

impl<T: ReadAt + ?Sized> ReadAt for &T {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }

    fn size(&self) -> u64 {
        (**self).size()
    }
}

impl<T: ReadAt + ?Sized> ReadAt for Box<T> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }

    fn size(&self) -> u64 {
        (**self).size()
    }
}

impl<T: ReadAt + ?Sized> ReadAt for Arc<T> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }

    fn size(&self) -> u64 {
        (**self).size()
    }
}

/// Fill `buf` from `offset`, failing on a short read.
fn read_exact_at<S: ReadAt + ?Sized>(source: &S, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        match source.read_at(offset + filled as u64, &mut buf[filled..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "DMG source ended at {} reading {} bytes at {offset}",
                        offset + filled as u64,
                        buf.len()
                    ),
                ));
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// `Read + Seek` over a [`ReadAt`] source, for parsing the trailer and plist.
struct SourceCursor<'a, S: ?Sized> {
    source: &'a S,
    position: u64,
}

impl<S: ReadAt + ?Sized> Read for SourceCursor<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.source.read_at(self.position, buf)?;
        self.position += read as u64;
        Ok(read)
    }
}

impl<S: ReadAt + ?Sized> Seek for SourceCursor<'_, S> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.source.size().checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        self.position = target.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start of the DMG",
            )
        })?;
        Ok(self.position)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Zlib,
    Bzip2,
    Lzfse,
    Xz,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Zero,
    /// `stored` bytes at `offset` in the source, then zeroes to the end of the run.
    Stored {
        offset: u64,
        stored: u64,
    },
    /// `length` bytes at `offset` in the source that decode to the whole run.
    Compressed {
        codec: Codec,
        offset: u64,
        length: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    start: u64,
    len: u64,
    content: Content,
}

impl Run {
    fn end(&self) -> u64 {
        self.start + self.len
    }
}

/// Random access to one partition of a DMG, decoded on demand.
pub struct PartitionReader<S> {
    source: S,
    /// Runs covering the partition back to back from offset 0: gaps are zero
    /// runs, adjacent zero runs and stored runs read in one piece are merged.
    runs: Vec<Run>,
    len: u64,
    cache: Mutex<DecodedRuns>,
}

impl<S: ReadAt> PartitionReader<S> {
    /// Open the main HFS+ / HFSX / APFS partition of the DMG in `source`, or
    /// its largest partition when it has none of those, checking the data
    /// fork and master checksums as [`DmgReader::new`] does.
    ///
    /// # Errors
    /// A malformed trailer, plist or block map, a checksum mismatch, a run
    /// compressed with ADC, or the source's I/O errors.
    pub fn open_main(source: S) -> Result<Self> {
        let (koly, partition) = {
            let cursor = SourceCursor {
                source: &source,
                position: 0,
            };
            let reader = DmgReader::with_options(cursor, DmgReaderOptions::default())?;
            let id = reader.main_partition_id()?;
            let partition = reader
                .partitions()
                .iter()
                .find(|partition| partition.id == id)
                .cloned()
                .ok_or_else(|| DppError::FileNotFound(format!("partition {id}")))?;
            (reader.koly().clone(), partition)
        };
        Self::new(source, &koly, &partition)
    }

    /// Read `partition` of the DMG whose trailer is `koly` from `source`.
    ///
    /// The block map is validated here: runs must lie inside the partition
    /// without overlapping, their stored bytes inside the source, and a
    /// stored run may not hold more bytes than it declares.
    ///
    /// # Errors
    /// A malformed block map or a run compressed with ADC.
    pub fn new(source: S, koly: &KolyHeader, partition: &PartitionEntry) -> Result<Self> {
        let len = partition
            .block_map
            .sector_count
            .checked_mul(SECTOR_SIZE)
            .ok_or_else(|| invalid("partition size overflows"))?;
        let source_len = source.size();
        let mut entries: Vec<&BlockRun> = partition
            .block_map
            .block_runs
            .iter()
            .filter(|run| !matches!(run.block_type, BlockType::Comment | BlockType::End))
            .collect();
        entries.sort_by_key(|run| run.sector_number);

        let mut runs = Vec::with_capacity(entries.len());
        let mut position = 0;
        for entry in entries {
            let start = entry.sector_number.checked_mul(SECTOR_SIZE);
            let run_len = entry.sector_count.checked_mul(SECTOR_SIZE);
            let (Some(start), Some(run_len)) = (start, run_len) else {
                return Err(invalid(format!(
                    "run at sector {} overflows",
                    entry.sector_number
                )));
            };
            let content = content_of(entry, run_len, koly.data_fork_offset, source_len)?;
            if run_len == 0 {
                continue;
            }
            let end = start
                .checked_add(run_len)
                .filter(|end| *end <= len)
                .ok_or_else(|| {
                    invalid(format!(
                        "run at sector {} ends beyond the partition's {} sectors",
                        entry.sector_number, partition.block_map.sector_count
                    ))
                })?;
            if start < position {
                return Err(invalid(format!(
                    "run at sector {} overlaps the previous run",
                    entry.sector_number
                )));
            }
            if start > position {
                push_run(
                    &mut runs,
                    Run {
                        start: position,
                        len: start - position,
                        content: Content::Zero,
                    },
                );
            }
            push_run(
                &mut runs,
                Run {
                    start,
                    len: run_len,
                    content,
                },
            );
            position = end;
        }
        if position < len {
            push_run(
                &mut runs,
                Run {
                    start: position,
                    len: len - position,
                    content: Content::Zero,
                },
            );
        }
        Ok(Self {
            source,
            runs,
            len,
            cache: Mutex::new(DecodedRuns::default()),
        })
    }
}

impl<S> PartitionReader<S> {
    /// Size of the partition in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the partition holds no bytes.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<S: ReadAt + Sync> PartitionReader<S> {
    /// Fill `buf` from `offset` within the partition and return the bytes
    /// read: fewer than requested only at the end of the partition.
    ///
    /// # Errors
    /// A run that does not decode to its declared length, or the source's I/O
    /// errors. A failed read may leave any part of `buf` overwritten.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let count = self.len.saturating_sub(offset).min(buf.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let end = offset + count as u64;
        let mut index = self.runs.partition_point(|run| run.end() <= offset);
        let mut rest = &mut buf[..count];
        let mut position = offset;
        let mut whole = Vec::new();
        while position < end {
            let run = *self
                .runs
                .get(index)
                .ok_or_else(|| invalid(format!("no run covers offset {position}")))?;
            let piece_end = run.end().min(end);
            let (piece, tail) =
                std::mem::take(&mut rest).split_at_mut((piece_end - position) as usize);
            rest = tail;
            let within = position - run.start;
            match run.content {
                Content::Zero => piece.fill(0),
                Content::Stored {
                    offset: stored_offset,
                    stored,
                } => {
                    let from_source =
                        stored.saturating_sub(within).min(piece.len() as u64) as usize;
                    let (data, zeroes) = piece.split_at_mut(from_source);
                    if !data.is_empty() {
                        read_exact_at(&self.source, stored_offset + within, data)?;
                    }
                    zeroes.fill(0);
                }
                Content::Compressed { .. } if within == 0 && piece_end == run.end() => {
                    whole.push((index, piece));
                }
                Content::Compressed { .. } => {
                    let decoded = self.decoded(index)?;
                    let from = within as usize;
                    piece.copy_from_slice(&decoded[from..from + piece.len()]);
                }
            }
            position = piece_end;
            index += 1;
        }
        self.decode_whole(&mut whole)?;
        Ok(count)
    }

    /// Decode compressed runs a read covers whole straight into their place
    /// in the read, in up to four parallel jobs when they add up to enough.
    fn decode_whole(&self, runs: &mut [(usize, &mut [u8])]) -> Result<()> {
        #[cfg(feature = "parallel")]
        {
            let bytes: usize = runs.iter().map(|(_, destination)| destination.len()).sum();
            if runs.len() > 1 && bytes >= PARALLEL_MIN_BYTES {
                let jobs = rayon::current_num_threads().clamp(1, 4);
                return runs
                    .par_chunks_mut(runs.len().div_ceil(jobs))
                    .try_for_each(|group| self.decode_group(group));
            }
        }
        self.decode_group(runs)
    }

    /// Decode `runs` in order, fetching the stored bytes of runs that lie back
    /// to back in the source with one read.
    fn decode_group(&self, runs: &mut [(usize, &mut [u8])]) -> Result<()> {
        if runs.is_empty() {
            return Ok(());
        }
        with_stored(|stored| self.decode_group_with(runs, stored))
    }

    /// [`Self::decode_group`] with the buffer for the stored bytes.
    fn decode_group_with(
        &self,
        runs: &mut [(usize, &mut [u8])],
        stored: &mut Vec<u8>,
    ) -> Result<()> {
        let mut start = 0;
        while start < runs.len() {
            let (first_offset, first_length) = self.compressed(runs[start].0)?.1;
            let mut stored_end = first_offset + first_length;
            let mut end = start + 1;
            while let Some((index, _)) = runs.get(end) {
                let (offset, length) = self.compressed(*index)?.1;
                if offset != stored_end || offset + length - first_offset > MAX_STORED_READ {
                    break;
                }
                stored_end = offset + length;
                end += 1;
            }
            let span = (stored_end - first_offset) as usize;
            grow(stored, span);
            read_exact_at(&self.source, first_offset, &mut stored[..span])?;
            for (index, destination) in &mut runs[start..end] {
                let (codec, (offset, length)) = self.compressed(*index)?;
                let relative = (offset - first_offset) as usize;
                let bytes = &stored[relative..relative + length as usize];
                if let Err(error) = decode(codec, bytes, destination) {
                    self.remember_corrupt(*index, &error);
                    return Err(error);
                }
            }
            start = end;
        }
        Ok(())
    }

    /// The decoded bytes of compressed run `index`, from the cache or decoded
    /// into it.
    fn decoded(&self, index: usize) -> Result<Arc<[u8]>> {
        if let Some(entry) = self.lock_cache().get(index) {
            return entry.into_result();
        }
        let run = self
            .runs
            .get(index)
            .ok_or_else(|| invalid(format!("run {index} does not exist")))?;
        let (codec, (offset, length)) = self.compressed(index)?;
        let length = length as usize;
        // Decoded in place in the buffer the cache keeps, not copied into it.
        let mut decoded: Arc<[u8]> = std::iter::repeat_n(0u8, run.len as usize).collect();
        let Some(target) = Arc::get_mut(&mut decoded) else {
            return Err(invalid(format!("run {index} decodes into a shared buffer")));
        };
        with_stored(|stored| {
            grow(stored, length);
            read_exact_at(&self.source, offset, &mut stored[..length])?;
            decode(codec, &stored[..length], target).inspect_err(|error| {
                self.remember_corrupt(index, error);
            })
        })?;
        let evicted = self
            .lock_cache()
            .insert(index, Decoded::Bytes(Arc::clone(&decoded)));
        drop(evicted);
        Ok(decoded)
    }

    /// The codec and the stored span of compressed run `index`.
    fn compressed(&self, index: usize) -> Result<(Codec, (u64, u64))> {
        match self.runs.get(index).map(|run| run.content) {
            Some(Content::Compressed {
                codec,
                offset,
                length,
            }) => Ok((codec, (offset, length))),
            _ => Err(invalid(format!("run {index} is not compressed"))),
        }
    }

    /// Keep a decode failure so the retries of a fault-tolerant reader, which
    /// re-read the run piece by piece, fail without decoding it again. Source
    /// I/O errors are not kept.
    fn remember_corrupt(&self, index: usize, error: &DppError) {
        if let DppError::Decompression(message) = error {
            let evicted = self
                .lock_cache()
                .insert(index, Decoded::Corrupt(message.as_str().into()));
            drop(evicted);
        }
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, DecodedRuns> {
        // The cache holds no invariant a panicking reader could break.
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a stored block run holds, validated against the partition and source.
fn content_of(
    entry: &BlockRun,
    run_len: u64,
    data_fork_offset: u64,
    source_len: u64,
) -> Result<Content> {
    let stored_at = |length: u64| {
        data_fork_offset
            .checked_add(entry.compressed_offset)
            .filter(|offset| {
                offset
                    .checked_add(length)
                    .is_some_and(|end| end <= source_len)
            })
            .ok_or_else(|| {
                invalid(format!(
                    "run at sector {} stores {length} bytes beyond the end of the file",
                    entry.sector_number
                ))
            })
    };
    let codec = match entry.block_type {
        BlockType::ZeroFill | BlockType::Comment | BlockType::End => return Ok(Content::Zero),
        BlockType::Raw | BlockType::Ignore => {
            if entry.compressed_length > run_len {
                return Err(invalid(format!(
                    "block run stores {} bytes but declares only {run_len}",
                    entry.compressed_length
                )));
            }
            if entry.compressed_length == 0 {
                return Ok(Content::Zero);
            }
            return Ok(Content::Stored {
                offset: stored_at(entry.compressed_length)?,
                stored: entry.compressed_length,
            });
        }
        BlockType::Adc => return Err(DppError::Unsupported("ADC compression".into())),
        BlockType::Zlib => Codec::Zlib,
        BlockType::Bzip2 => Codec::Bzip2,
        BlockType::Lzfse => Codec::Lzfse,
        BlockType::Xz => Codec::Xz,
    };
    if run_len > MAX_COMPRESSED_RUN || entry.compressed_length > MAX_COMPRESSED_RUN {
        return Err(DppError::Unsupported(format!(
            "compressed run at sector {} larger than {MAX_COMPRESSED_RUN} bytes",
            entry.sector_number
        )));
    }
    Ok(Content::Compressed {
        codec,
        offset: stored_at(entry.compressed_length)?,
        length: entry.compressed_length,
    })
}

/// Append `run`, merging it into the previous run when both are zeroes or
/// both are stored bytes that one read fetches.
fn push_run(runs: &mut Vec<Run>, run: Run) {
    if let Some(last) = runs.last_mut() {
        match (last.content, run.content) {
            (Content::Zero, Content::Zero) => {
                last.len += run.len;
                return;
            }
            (
                Content::Stored { offset, stored },
                Content::Stored {
                    offset: next_offset,
                    stored: next_stored,
                },
            ) if stored == last.len && offset + stored == next_offset => {
                last.content = Content::Stored {
                    offset,
                    stored: stored + next_stored,
                };
                last.len += run.len;
                return;
            }
            _ => {}
        }
    }
    runs.push(run);
}

/// Decode one compressed run, which must yield exactly `destination.len()`
/// bytes; further output is ignored, as the streaming decoders always did.
fn decode(codec: Codec, stored: &[u8], destination: &mut [u8]) -> Result<()> {
    match codec {
        Codec::Zlib => inflate_exact(stored, destination),
        Codec::Bzip2 => decode_exact(
            &mut bzip2::read::BzDecoder::new(stored),
            destination,
            "bzip2",
        ),
        Codec::Lzfse => decode_lzfse_exact(stored, destination),
        Codec::Xz => decode_exact(
            &mut lzma_rust2::XzReader::new(stored, false),
            destination,
            "xz",
        ),
    }
}

/// Inflate a zlib stream into `destination` with a single `Finish` call.
fn inflate_exact(stored: &[u8], destination: &mut [u8]) -> Result<()> {
    let mut inflater = match INFLATER.with(Cell::take) {
        Some(mut inflater) => {
            inflater.reset(true);
            inflater
        }
        None => flate2::Decompress::new(true),
    };
    let status = inflater.decompress(stored, destination, flate2::FlushDecompress::Finish);
    let decoded = inflater.total_out();
    INFLATER.with(|cell| cell.set(Some(inflater)));
    status.map_err(|error| DppError::Decompression(format!("zlib: {error}")))?;
    if decoded != destination.len() as u64 {
        return Err(DppError::Decompression(format!(
            "zlib decoded {decoded} bytes, expected {}",
            destination.len()
        )));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> DppError {
    DppError::InvalidBlockMap(message.into())
}

#[derive(Clone)]
enum Decoded {
    Bytes(Arc<[u8]>),
    Corrupt(Arc<str>),
}

impl Decoded {
    fn size(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Corrupt(message) => message.len(),
        }
    }

    fn into_result(self) -> Result<Arc<[u8]>> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Corrupt(message) => Err(DppError::Decompression(message.to_string())),
        }
    }
}

/// Least recently used decoded runs, bounded by [`CACHE_BYTES`] and
/// [`CACHE_ENTRIES`].
#[derive(Default)]
struct DecodedRuns {
    entries: HashMap<usize, (Decoded, u64)>,
    bytes: usize,
    clock: u64,
}

impl DecodedRuns {
    fn get(&mut self, index: usize) -> Option<Decoded> {
        self.clock += 1;
        let (decoded, used) = self.entries.get_mut(&index)?;
        *used = self.clock;
        Some(decoded.clone())
    }

    /// Keep `decoded` for run `index`, and return the entries it pushes out.
    /// The caller drops them once the lock is released: freeing a decoded run
    /// returns its memory to the system, which should not hold up readers
    /// waiting for the cache.
    fn insert(&mut self, index: usize, decoded: Decoded) -> Vec<Decoded> {
        let mut evicted = Vec::new();
        self.clock += 1;
        self.bytes += decoded.size();
        if let Some((previous, _)) = self.entries.insert(index, (decoded, self.clock)) {
            self.bytes -= previous.size();
            evicted.push(previous);
        }
        while (self.bytes > CACHE_BYTES || self.entries.len() > CACHE_ENTRIES)
            && self.entries.len() > 1
        {
            let oldest = self
                .entries
                .iter()
                .filter(|(key, _)| **key != index)
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| *key);
            let Some((old, _)) = oldest.and_then(|key| self.entries.remove(&key)) else {
                break;
            };
            self.bytes -= old.size();
            evicted.push(old);
        }
        evicted
    }
}

#[cfg(test)]
#[path = "partition_tests.rs"]
mod tests;
