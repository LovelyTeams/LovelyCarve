//! Cacheless, ordered bulk reads. Each worker decodes into its own output span;
//! no full-image allocation and no changes to checksum or length validation.
//!
//! A worker fetches the stored bytes of consecutive chunks that lie back to back
//! in one segment with a single positioned read, then decodes every full chunk
//! straight into the caller's buffer. Only a partial first or last chunk goes
//! through a scratch page.
use rayon::prelude::*;

use super::{EwfError, EwfReader, Result};
use crate::chunk_decode::{decode_stored, stored_len};
use crate::sections::Chunk;

/// Upper bound on one coalesced read of stored chunk bytes (and its buffer),
/// unless a single chunk is larger.
const MAX_RUN_BYTES: u64 = 2 * 1024 * 1024;

impl EwfReader {
    pub(super) fn read_bulk_at(&self, buffer: &mut [u8], offset: u64) -> Result<usize> {
        let count = self
            .total_size
            .saturating_sub(offset)
            .min(buffer.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let chunk_size = self.page_len()?;
        let first_id = usize::try_from(offset / self.chunk_size)
            .map_err(|_| EwfError::Parse("EWF chunk index exceeds address space".into()))?;
        let within_chunk = (offset % self.chunk_size) as usize;
        let mut body = &mut buffer[..count];
        let mut body_first = first_id;
        if within_chunk != 0 {
            let head_len = count.min(chunk_size - within_chunk);
            let (head, rest) = body.split_at_mut(head_len);
            let page = self.decompress_chunk(first_id)?;
            head.copy_from_slice(&page[within_chunk..within_chunk + head_len]);
            body = rest;
            body_first += 1;
        }
        if body.is_empty() {
            return Ok(count);
        }
        // Four coarse jobs keep I/O/decode overlapping without scheduling one
        // Rayon job per 32 KiB chunk or occupying every core in the desktop.
        let workers = rayon::current_num_threads().min(4);
        let job_chunks = body.len().div_ceil(workers).div_ceil(chunk_size).max(1);
        body.par_chunks_mut(job_chunks * chunk_size)
            .enumerate()
            .try_for_each(|(index, destination)| {
                self.decode_span(body_first + index * job_chunks, destination)
            })?;
        Ok(count)
    }

    /// Decode the consecutive chunks from `first` that fill `destination`,
    /// which starts on a chunk boundary.
    fn decode_span(&self, first: usize, destination: &mut [u8]) -> Result<()> {
        let chunk_size = self.page_len()?;
        let chunks = self.chunks.get_range(
            first,
            destination.len().div_ceil(chunk_size),
            &self.segments,
        )?;
        let mut stored = Vec::new();
        let mut partial = Vec::new();
        let mut start = 0;
        while start < chunks.len() {
            let end = self.run_end(&chunks, start)?;
            let run_offset = chunks[start].offset();
            let last = &chunks[end - 1];
            let run_len =
                (last.offset() - run_offset) as usize + stored_len(last, self.chunk_size)?;
            if stored.len() < run_len {
                stored.resize(run_len, 0);
            }
            let read = self
                .segment_of(&chunks[start], first + start)?
                .read_at(&mut stored[..run_len], run_offset)?;
            for (index, chunk) in chunks.iter().enumerate().take(end).skip(start) {
                // A short read ends at the segment's end: a chunk sees only the
                // bytes its own positioned read would have returned.
                let relative = (chunk.offset() - run_offset) as usize;
                let length = stored_len(chunk, self.chunk_size)?;
                let bytes = &stored[relative.min(read)..(relative + length).min(read)];
                let required = self.required_len(first + index);
                let page_end = ((index + 1) * chunk_size).min(destination.len());
                let target = &mut destination[index * chunk_size..page_end];
                if target.len() == chunk_size {
                    decode_stored(bytes, chunk, self.compression_method, required, target)?;
                } else {
                    partial.resize(chunk_size, 0);
                    decode_stored(
                        bytes,
                        chunk,
                        self.compression_method,
                        required,
                        &mut partial,
                    )?;
                    target.copy_from_slice(&partial[..target.len()]);
                }
            }
            start = end;
        }
        Ok(())
    }

    /// End (exclusive) of the run of chunks from `start` that one read can
    /// fetch: same segment, each stored directly after the previous one, and
    /// at most [`MAX_RUN_BYTES`] in total unless the first chunk alone is larger.
    fn run_end(&self, chunks: &[Chunk], start: usize) -> Result<usize> {
        let first = &chunks[start];
        let mut stored_end = first.offset() + stored_len(first, self.chunk_size)? as u64;
        let mut end = start + 1;
        while let Some(next) = chunks.get(end) {
            let next_end = next.offset() + stored_len(next, self.chunk_size)? as u64;
            if next.segment_idx() != first.segment_idx()
                || next.offset() != stored_end
                || next_end - first.offset() > MAX_RUN_BYTES
            {
                break;
            }
            stored_end = next_end;
            end += 1;
        }
        Ok(end)
    }
}
