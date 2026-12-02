//! Ranged reads of ext4 inode content: reads at any offset into the caller's
//! buffer, and the byte ranges that hold stored data.

use super::{inode_number_to_u32, Ext4Inode, Ext4Volume};
use crate::core::filesystem::fs_dispatch::RangeRead;
use crate::core::filesystem::volumes::ext4_raw::{plan_data_pieces, DataPiece};
use crate::core::filesystem::volumes::lvm::read_backing_into_direct;

impl Ext4Volume {
    /// Read `[offset, offset + length)` of the inode's content (cut short at
    /// end of file). An extent file reads only the pieces of
    /// [`plan_data_pieces`] that the range covers: the bytes are those of
    /// [`Self::stream_inode_data`], at a cost of O(length) instead of the
    /// O(offset) of streaming up to the range.
    ///
    /// Why not `open_inode_by_index` + `read_bytes`: the vendored ext4-view
    /// reads one block per `read_bytes` call, so a large preview (up to
    /// 128 MiB) would turn into some thirty thousand random reads of a
    /// container image. Reading by piece is one read per piece.
    pub fn read_inode_range(
        &self,
        inode: &Ext4Inode,
        offset: u64,
        length: usize,
    ) -> anyhow::Result<Vec<u8>> {
        let requested_end = offset.saturating_add(u64::try_from(length)?);
        let end = inode.size.min(requested_end);
        if offset >= end {
            return Ok(Vec::new());
        }
        let mut out = vec![0u8; usize::try_from(end - offset)?];
        let mut filled = 0usize;
        self.with_range_reader(inode, &mut |read_at| {
            filled = read_at(offset, &mut out)?;
            Ok(())
        })?;
        out.truncate(filled);
        Ok(out)
    }

    /// Open once, read at any offset many times: the reader handed to `run`
    /// reads `[offset, offset + buffer.len())` (cut short at end of file)
    /// into the caller's buffer and returns the bytes read. The data pieces
    /// are resolved here once, so a scan that walks a large file block by
    /// block does not reread the inode and the extent tree for every block.
    /// The buffer may hold stale bytes: holes and unwritten ranges are zeroed
    /// as they are read. The bytes are those of [`Self::stream_inode_data`].
    pub fn with_range_reader(
        &self,
        inode: &Ext4Inode,
        run: &mut dyn FnMut(RangeRead<'_>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        if inode.flags & 0x800 != 0 {
            anyhow::bail!("ext4 inode {} is encrypted", inode.number);
        }
        if inode.is_inline_data() && inode.journal_order.is_some() {
            let bytes = super::journal_entries::journal_inline_bytes(inode)?;
            return run(&mut |offset, buffer| {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let count = buffer.len().min(bytes.len() - start);
                buffer[..count].copy_from_slice(&bytes[start..start + count]);
                Ok(count)
            });
        }
        if inode.is_inline_data() {
            return run(&mut |offset, buffer| self.read_inline_range(inode, offset, buffer));
        }
        // Holes and unwritten ranges read as zero; `data_runs` checks the
        // allocated ranges against the volume bounds.
        let runs = self.data_runs(inode)?;
        let pieces = plan_data_pieces(&runs, inode.size, self.image.len());
        // The piece the last read ended in and its logical start: a read that
        // continues from there resumes the search at this piece.
        let mut cursor = (0usize, 0u64);
        run(&mut |offset, buffer| self.read_pieces(inode, &pieces, &mut cursor, offset, buffer))
    }

    /// The byte ranges `(offset, length)` of the inode's content that hold
    /// stored data, ascending and merged where they touch. Everything outside
    /// them (holes, unwritten ranges) reads as zero without touching the
    /// image.
    pub fn data_ranges(&self, inode: &Ext4Inode) -> anyhow::Result<Vec<(u64, u64)>> {
        if inode.size == 0 {
            return Ok(Vec::new());
        }
        if inode.is_inline_data() {
            return Ok(vec![(0, inode.size)]);
        }
        let runs = self.data_runs(inode)?;
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut logical = 0u64;
        for piece in plan_data_pieces(&runs, inode.size, self.image.len()) {
            let len = piece.len();
            if let DataPiece::Data { .. } = piece {
                match ranges.last_mut() {
                    Some((start, run)) if *start + *run == logical => *run += len,
                    _ => ranges.push((logical, len)),
                }
            }
            logical += len;
        }
        Ok(ranges)
    }

    /// A ranged read of inline data (the checked reader joins `i_block` and
    /// `system.data`).
    fn read_inline_range(
        &self,
        inode: &Ext4Inode,
        offset: u64,
        buffer: &mut [u8],
    ) -> anyhow::Result<usize> {
        let end = inode
            .size
            .min(offset.saturating_add(u64::try_from(buffer.len())?));
        if offset >= end {
            return Ok(0);
        }
        let out = &mut buffer[..usize::try_from(end - offset)?];
        let mut file = self
            .fs
            .open_inode_by_index(inode_number_to_u32(inode.number)?)?;
        file.seek_to(offset)?;
        let mut filled = 0;
        while filled < out.len() {
            let read = file.read_bytes(&mut out[filled..])?;
            if read == 0 {
                anyhow::bail!("ext4 inode {} ended before EOF", inode.number);
            }
            filled += read;
        }
        Ok(out.len())
    }

    /// Read `[offset, offset + buffer.len())` (cut short at end of file) into
    /// `buffer` piece by piece. `cursor` remembers the piece the last read
    /// ended in: a read further on resumes there, a read further back starts
    /// over.
    fn read_pieces(
        &self,
        inode: &Ext4Inode,
        pieces: &[DataPiece],
        cursor: &mut (usize, u64),
        offset: u64,
        buffer: &mut [u8],
    ) -> anyhow::Result<usize> {
        let end = inode
            .size
            .min(offset.saturating_add(u64::try_from(buffer.len())?));
        if offset >= end {
            return Ok(0);
        }
        let out = &mut buffer[..usize::try_from(end - offset)?];
        if offset < cursor.1 {
            *cursor = (0, 0);
        }
        let (mut index, mut logical) = *cursor;
        while let Some(piece) = pieces.get(index) {
            let piece_end = logical + piece.len();
            let from = logical.max(offset);
            let to = piece_end.min(end);
            if from < to {
                let dst = &mut out[usize::try_from(from - offset)?..usize::try_from(to - offset)?];
                match piece {
                    DataPiece::Data { physical, .. } => {
                        // File content goes straight to the backend, not
                        // through the block cache. A short read from the
                        // source is an error: an export or a hash must not
                        // take padding for evidence.
                        if read_backing_into_direct(
                            &self.image,
                            self.layout.as_ref(),
                            physical + (from - logical),
                            dst,
                        )? != dst.len()
                        {
                            anyhow::bail!("short ext4 inode {} range read", inode.number);
                        }
                    }
                    DataPiece::Zero(_) => dst.fill(0),
                }
            }
            // A read that ends inside this piece stays on it: the next read
            // in sequence starts with what is left of it.
            if piece_end >= end {
                break;
            }
            logical = piece_end;
            index += 1;
        }
        *cursor = (index, logical);
        Ok(out.len())
    }
}
