//! Blocks of a volume that was not unmounted. The journal holds the newest
//! version of those that did not reach their place in time; ext4-view finds them
//! when it opens the volume.

use std::ops::Range;

use super::Ext4Volume;
use crate::core::common::error::Failure;
use crate::core::filesystem::tree::fs_tree::FsDataRun;

impl Ext4Volume {
    /// The newest version of filesystem block `block`.
    pub(super) fn read_block(&self, block: u64) -> anyhow::Result<Vec<u8>> {
        let mut data = vec![0; self.block_size as usize];
        self.fs
            .read_block(block, &mut data)
            .map_err(|error| anyhow::anyhow!("ext block {block}: {error}"))?;
        Ok(data)
    }

    /// What the place of filesystem block `block` holds, if only the journal has
    /// its newest version.
    pub(super) fn superseded_block(&self, block: u64) -> anyhow::Result<Option<Vec<u8>>> {
        if self
            .fs
            .layout()
            .replayed_blocks(block..block + 1)
            .is_empty()
        {
            return Ok(None);
        }
        self.read_partition_range(block * self.block_size, self.block_size as usize)
            .map(Some)
    }

    /// `runs` with the blocks in the journal whose newest version is there. The
    /// journal logs the targets of long symbolic links, large attribute values
    /// and, in `data=journal` mode, the content of files.
    pub(super) fn replayed_runs(&self, runs: Vec<FsDataRun>) -> anyhow::Result<Vec<FsDataRun>> {
        let layout = self.fs.layout();
        if layout.replayed_blocks(0..u64::MAX).is_empty() {
            return Ok(runs);
        }
        let base = self.location.base_offset;
        let mut replayed: Vec<FsDataRun> = Vec::with_capacity(runs.len());
        let mut add = |logical: Range<u64>, physical_offset: u64| {
            let length = logical.end - logical.start;
            match replayed.last_mut() {
                _ if length == 0 => {}
                Some(last)
                    if last.logical_offset + last.length == logical.start
                        && last.physical_offset + last.length == physical_offset =>
                {
                    last.length += length;
                }
                _ => replayed.push(FsDataRun {
                    logical_offset: logical.start,
                    physical_offset,
                    length,
                }),
            }
        };
        for run in runs {
            let end = run.logical_offset + run.length;
            let in_place = |logical: u64| run.physical_offset + (logical - run.logical_offset);
            let first = (run.physical_offset - base) / self.block_size;
            let blocks = first..first + run.length.div_ceil(self.block_size);
            let mut logical = run.logical_offset;
            for block in layout.replayed_blocks(blocks) {
                let start = run.logical_offset + (block.block_index - first) * self.block_size;
                let copy = self.block_offset(block.copy_index).ok_or_else(|| {
                    anyhow::anyhow!(Failure::corrupt("ext journal exceeds the volume"))
                })?;
                add(logical..start, in_place(logical));
                logical = end.min(start + self.block_size);
                let mut from = start;
                if block.is_escaped {
                    // It starts like the journal's own first block.
                    from = logical.min(start + 4);
                    add(start..from, self.journal_offset()?);
                }
                add(from..logical, copy + (from - start));
            }
            add(logical..end, in_place(logical));
        }
        Ok(replayed)
    }

    /// Where filesystem block `block` lies in the backing; `None` outside the
    /// volume.
    pub(super) fn block_offset(&self, block: u64) -> Option<u64> {
        let offset = block.checked_mul(self.block_size)?;
        let end = offset.checked_add(self.block_size)?;
        (end <= self.location.length_bytes).then_some(self.location.base_offset + offset)
    }

    /// Where the journal starts.
    fn journal_offset(&self) -> anyhow::Result<u64> {
        let missing = || anyhow::anyhow!(Failure::corrupt("ext volume without a journal"));
        let inode = self.read_inode(self.journal_inode()?.ok_or_else(missing)?)?;
        let runs = self.runs_in_place(&inode)?;
        Ok(runs.first().ok_or_else(missing)?.physical_offset)
    }
}
