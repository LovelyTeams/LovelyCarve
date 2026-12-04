//! Windows Overlay Filter file-provider streams, with bounded random-access chunks.
//!
//! A read opens the `WofCompressedData` stream once, takes chunk offsets from a
//! cached window of the offset table, fetches the stored bytes of consecutive
//! chunks with one read and decodes every chunk it covers whole straight into
//! the caller's buffer, on several threads if there are many. Only a chunk read
//! in part is kept decoded for the next read.
use std::cell::RefCell;

use super::*;
use super::{data_stream::DataStream, reparse::ReparsePoint};
use anyhow::{ensure, Context};
use ntfs::{NtfsAttributeItem, XpressChunk, XpressDecoder};
use rayon::prelude::*;

use crate::core::common::error::Failure;

/// Offset-table entries read and kept at a time (a few in tests, so that the
/// small fixtures cross windows).
const OFFSET_WINDOW: u64 = if cfg!(test) { 5 } else { 16 * 1024 };
/// Upper bound on one read of the stored bytes of consecutive chunks, unless a
/// single chunk is larger (10 KiB in tests, so that reads split into groups).
const MAX_STORED_READ: u64 = if cfg!(test) {
    10 * 1024
} else {
    2 * 1024 * 1024
};

/// Smallest part of a read one parallel job decodes (two chunks in tests).
/// Hashing and exporting read 1 MiB at a time.
const MIN_JOB_BYTES: usize = if cfg!(test) { 8 << 10 } else { 256 << 10 };
/// Most jobs one read is split into.
const MAX_JOBS: usize = 4;

thread_local! {
    /// The decoder of a thread. Its tables are large next to most files.
    static XPRESS: RefCell<Box<XpressDecoder>> = RefCell::default();
}

pub(super) struct WofStream<'n, 'f> {
    item: NtfsAttributeItem<'n, 'f>,
    state: WofState,
}

struct WofState {
    length: u64,
    stored_length: u64,
    position: u64,
    algorithm: u32,
    chunk_size: usize,
    chunks: u64,
    offset_width: usize,
    payload_start: u64,
    cluster_size: u32,
    record: u64,
    /// Offset-table entries `window_first..window_first + window.len()`.
    window_first: u64,
    window: Vec<u64>,
    cached: Option<u64>,
    decoded: Vec<u8>,
    stored: Vec<u8>,
}

impl<'n, 'f> WofStream<'n, 'f> {
    pub(super) fn new<T: Read + Seek>(
        file: &'f ntfs::NtfsFile<'n>,
        fs: &mut T,
        point: ReparsePoint,
        length: u64,
        cluster_size: u32,
        record: u64,
    ) -> Result<Self> {
        ensure!(
            point.data.len() == 16,
            Failure::corrupt("invalid WOF file-provider metadata length")
        );
        let words: Vec<_> = point
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect();
        ensure!(
            words[0] == 1 && words[2] == 1,
            Failure::unsupported("unsupported WOF metadata version")
        );
        ensure!(
            words[1] == 2,
            Failure::unsupported(format!(
                "WOF provider {} requires external WIM resources; logical data unavailable",
                words[1]
            ))
        );
        let algorithm = words[3];
        let chunk_size = match algorithm {
            0 => 4096,
            1 => 32768,
            2 => 8192,
            3 => 16384,
            _ => anyhow::bail!(Failure::unsupported(format!(
                "unsupported WOF compression algorithm {algorithm}"
            ))),
        };
        let item = file
            .data(fs, "WofCompressedData")
            .context("WOF file is missing WofCompressedData")??;
        let attribute = item.to_attribute()?;
        reject_unreadable_attribute(attribute.flags(), record)?;
        ensure!(
            !attribute.flags().contains(NtfsAttributeFlags::COMPRESSED),
            Failure::corrupt("nested NTFS/WOF compression is invalid")
        );
        let stored_length = attribute.value_length();
        let offset_width = if stored_length > u64::from(u32::MAX) {
            8
        } else {
            4
        };
        let chunks = length.div_ceil(chunk_size as u64);
        let payload_start = chunks
            .saturating_sub(1)
            .checked_mul(offset_width as u64)
            .context(Failure::corrupt("WOF offset table overflow"))?;
        ensure!(
            payload_start <= stored_length,
            Failure::corrupt("truncated WOF offset table")
        );
        ensure!(
            length != 0 || stored_length == 0,
            "nonempty WOF payload for empty file"
        );
        Ok(Self {
            item,
            state: WofState {
                length,
                stored_length,
                position: 0,
                algorithm,
                chunk_size,
                chunks,
                offset_width,
                payload_start,
                cluster_size,
                record,
                window_first: 0,
                window: Vec::new(),
                cached: None,
                decoded: Vec::new(),
                stored: Vec::new(),
            },
        })
    }

    pub(super) fn len(&self) -> u64 {
        self.state.length
    }

    pub(super) fn seek(&mut self, position: SeekFrom) -> Result<u64> {
        let SeekFrom::Start(offset) = position else {
            anyhow::bail!("WOF requires an absolute seek");
        };
        self.state.position = offset;
        Ok(offset)
    }

    pub(super) fn read<T: Read + Seek>(&mut self, fs: &mut T, buffer: &mut [u8]) -> Result<usize> {
        let state = &mut self.state;
        let wanted = state
            .length
            .saturating_sub(state.position)
            .min(buffer.len() as u64) as usize;
        if wanted == 0 {
            return Ok(0);
        }
        let chunk_size = state.chunk_size as u64;
        let attribute = self.item.to_attribute()?;
        // Opened only once a chunk has to be loaded.
        let mut value = None;
        let mut filled = 0;
        while filled < wanted {
            let chunk = state.position / chunk_size;
            let inside = (state.position % chunk_size) as usize;
            if state.cached != Some(chunk) {
                let value = match &mut value {
                    Some(value) => value,
                    None => value.insert(DataStream::new(
                        &attribute,
                        fs,
                        state.cluster_size,
                        state.record,
                    )?),
                };
                let last = (state.position + (wanted - filled) as u64 - 1) / chunk_size;
                filled += state.load(value, fs, chunk, last, &mut buffer[filled..wanted])?;
                continue;
            }
            let count = (wanted - filled).min(state.decoded.len() - inside);
            buffer[filled..filled + count].copy_from_slice(&state.decoded[inside..inside + count]);
            state.position += count as u64;
            filled += count;
        }
        Ok(filled)
    }
}

impl WofState {
    /// Logical length of chunk `chunk`.
    fn expected(&self, chunk: u64) -> usize {
        (self.length - chunk * self.chunk_size as u64).min(self.chunk_size as u64) as usize
    }

    /// Payload offset where chunk `chunk` starts (`chunks` for the payload end).
    fn boundary<T: Read + Seek>(
        &mut self,
        value: &mut DataStream<'_, '_>,
        fs: &mut T,
        chunk: u64,
    ) -> Result<u64> {
        if chunk == 0 {
            return Ok(0);
        }
        if chunk == self.chunks {
            return Ok(self.stored_length - self.payload_start);
        }
        let entry = chunk - 1;
        if !(self.window_first..self.window_first + self.window.len() as u64).contains(&entry) {
            self.load_window(value, fs, entry)?;
        }
        Ok(self.window[(entry - self.window_first) as usize])
    }

    /// Read offset-table entries from `first` into the window.
    fn load_window<T: Read + Seek>(
        &mut self,
        value: &mut DataStream<'_, '_>,
        fs: &mut T,
        first: u64,
    ) -> Result<()> {
        self.window.clear();
        let count = (self.chunks - 1 - first).min(OFFSET_WINDOW) as usize;
        let mut bytes = vec![0u8; count * self.offset_width];
        value.seek(fs, SeekFrom::Start(first * self.offset_width as u64))?;
        let mut filled = 0;
        while filled < bytes.len() {
            let read = value.read(fs, &mut bytes[filled..])?;
            ensure!(read > 0, Failure::corrupt("truncated WOF chunk offset"));
            filled += read;
        }
        self.window
            .extend(bytes.chunks_exact(self.offset_width).map(|entry| {
                let mut word = [0u8; 8];
                word[..entry.len()].copy_from_slice(entry);
                u64::from_le_bytes(word)
            }));
        self.window_first = first;
        Ok(())
    }

    /// Load chunks from `chunk` (where the position lies) up to `last` whose
    /// stored bytes fit one read, decode them into `out` from the position on,
    /// and return the bytes written. Whole chunks decode straight into `out`;
    /// a chunk read in part is decoded into the cache and stays there.
    fn load<T: Read + Seek>(
        &mut self,
        value: &mut DataStream<'_, '_>,
        fs: &mut T,
        chunk: u64,
        last: u64,
        out: &mut [u8],
    ) -> Result<usize> {
        self.cached = None;
        let limit = self.stored_length - self.payload_start;
        let mut offsets = vec![self.boundary(value, fs, chunk)?];
        let mut next = chunk;
        loop {
            let end = self.boundary(value, fs, next + 1)?;
            let start = offsets[offsets.len() - 1];
            ensure!(
                start < end && end <= limit,
                Failure::corrupt("invalid WOF chunk offsets")
            );
            ensure!(
                usize::try_from(end - start)? <= self.expected(next),
                "WOF compressed chunk exceeds logical chunk size"
            );
            offsets.push(end);
            next += 1;
            if next > last
                || self
                    .boundary(value, fs, next + 1)?
                    .saturating_sub(offsets[0])
                    > MAX_STORED_READ
            {
                break;
            }
        }
        let base = offsets[0];
        let span = usize::try_from(offsets[offsets.len() - 1] - base)?;
        self.stored.resize(span, 0);
        value.seek(fs, SeekFrom::Start(self.payload_start + base))?;
        let mut filled = 0;
        while filled < span {
            let read = value.read(fs, &mut self.stored[filled..span])?;
            ensure!(read > 0, Failure::corrupt("truncated WOF compressed chunk"));
            filled += read;
        }
        let wanted = out.len();
        let mut rest = out;
        let mut whole = Vec::new();
        for (index, current) in (chunk..next).enumerate() {
            if rest.is_empty() {
                break;
            }
            let stored = &self.stored
                [(offsets[index] - base) as usize..(offsets[index + 1] - base) as usize];
            let expected = self.expected(current);
            let inside = (self.position % self.chunk_size as u64) as usize;
            let count = rest.len().min(expected - inside);
            let (output, behind) = std::mem::take(&mut rest).split_at_mut(count);
            rest = behind;
            self.position += count as u64;
            if count == expected {
                whole.push(XpressChunk { stored, output });
                continue;
            }
            self.decoded.resize(expected, 0);
            let part = XpressChunk {
                stored,
                output: &mut self.decoded,
            };
            decode(self.algorithm, self.chunk_size, &mut [part])?;
            output.copy_from_slice(&self.decoded[inside..inside + count]);
            self.cached = Some(current);
        }
        let written = wanted - rest.len();
        let jobs = (written / MIN_JOB_BYTES).min(MAX_JOBS);
        if jobs < 2 {
            decode(self.algorithm, self.chunk_size, &mut whole)?;
        } else {
            let job = whole.len().div_ceil(jobs).max(1);
            whole
                .par_chunks_mut(job)
                .try_for_each(|part| decode(self.algorithm, self.chunk_size, part))?;
        }
        Ok(written)
    }
}

/// Decode stored chunks into buffers of exactly their logical lengths.
fn decode(algorithm: u32, chunk_size: usize, chunks: &mut [XpressChunk<'_>]) -> Result<()> {
    for chunk in chunks.iter_mut() {
        // A chunk that would not get smaller is stored as it is. Without a
        // buffer, nothing below decodes it.
        if chunk.stored.len() == chunk.output.len() {
            std::mem::take(&mut chunk.output).copy_from_slice(chunk.stored);
        }
    }
    if algorithm != 1 {
        return XPRESS
            .with_borrow_mut(|decoder| decoder.decompress(chunks))
            .context("WOF XPRESS-Huffman decode");
    }
    for chunk in chunks.iter_mut().filter(|chunk| !chunk.output.is_empty()) {
        ms_compress::lzx::decompress_lzx(chunk.stored, chunk.output, chunk_size)
            .context("WOF LZX decode")?;
    }
    Ok(())
}
