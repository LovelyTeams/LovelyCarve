//! Ranged reads of ext4 inode content: reads at any offset into the caller's
//! buffer, and the byte ranges that hold stored data.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use super::{inode_number_to_u32, Ext4Inode, Ext4Volume};
use crate::core::evidence::image::Traced;
use crate::core::filesystem::fs_dispatch::RangeRead;
use crate::core::filesystem::volumes::ext4_raw::{plan_data_pieces, DataPiece};
use crate::core::filesystem::volumes::lvm::read_backing_into_direct;

/// A file in fewer pieces is hardly worth keeping: its inode names them all.
const MIN_KEPT_PIECES: usize = 10;
/// Files kept per volume. The parts of one disk image are read in turn.
const MAX_KEPT_FILES: usize = 16;

/// The pieces of a file, each with its place in the file.
type FilePieces = Rc<[(u64, DataPiece)]>;

/// Files of a volume by inode number and journal version, the one found first in
/// front.
pub(super) type KeptFiles = RefCell<VecDeque<((u64, Option<u32>), Traced<FilePieces>)>>;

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
        let pieces = self.file_pieces(inode)?;
        run(&mut |offset, buffer| self.read_pieces(inode, &pieces, offset, buffer))
    }

    /// The pieces of the inode's content. A disk image or a database is read in
    /// thousands of ranges, so a file in many pieces is kept for the next one.
    fn file_pieces(&self, inode: &Ext4Inode) -> anyhow::Result<FilePieces> {
        let file = (inode.number, inode.journal_order);
        let kept = self.kept_files.borrow();
        if let Some((_, pieces)) = kept.iter().find(|(number, _)| *number == file) {
            return Ok(Rc::clone(pieces.get()));
        }
        drop(kept);
        let pieces = Traced::read(|| {
            // Holes and unwritten ranges read as zero; `data_runs` checks the
            // allocated ranges against the volume bounds.
            let runs = self.data_runs(inode)?;
            let mut end = 0u64;
            let pieces = plan_data_pieces(&runs, inode.size, self.image.len())
                .into_iter()
                .map(|piece| {
                    let start = end;
                    end += piece.len();
                    (start, piece)
                });
            Ok(pieces.collect::<FilePieces>())
        })?;
        let found = Rc::clone(pieces.get());
        if found.len() >= MIN_KEPT_PIECES {
            let mut kept = self.kept_files.borrow_mut();
            if kept.len() == MAX_KEPT_FILES {
                kept.pop_front();
            }
            kept.push_back((file, pieces));
        }
        Ok(found)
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
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for &(start, piece) in self.file_pieces(inode)?.iter() {
            if let DataPiece::Data { len, .. } = piece {
                match ranges.last_mut() {
                    Some((first, length)) if *first + *length == start => *length += len,
                    _ => ranges.push((start, len)),
                }
            }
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
    /// `buffer` piece by piece.
    fn read_pieces(
        &self,
        inode: &Ext4Inode,
        pieces: &[(u64, DataPiece)],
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
        let first = pieces
            .partition_point(|(start, _)| *start <= offset)
            .saturating_sub(1);
        for &(start, piece) in &pieces[first..] {
            if start >= end {
                break;
            }
            let from = start.max(offset);
            let to = (start + piece.len()).min(end);
            let dst = &mut out[usize::try_from(from - offset)?..usize::try_from(to - offset)?];
            match piece {
                DataPiece::Data { physical, .. } => {
                    // File content goes straight to the backend, not
                    // through the block cache. A short read from the
                    // source is an error: an export or a hash must not
                    // take padding for evidence.
                    if read_backing_into_direct(
                        &self.image,
                        self.location.layout.as_ref(),
                        physical + (from - start),
                        dst,
                    )? != dst.len()
                    {
                        anyhow::bail!("short ext4 inode {} range read", inode.number);
                    }
                }
                DataPiece::Zero(_) => dst.fill(0),
            }
        }
        Ok(out.len())
    }
}
