// Copyright 2025 Google LLC
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

use crate::block_index::FsBlockIndex;
use crate::block_size::BlockSize;
use crate::error::Ext4Error;
use crate::util::usize_from_u32;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

/// Number of slots a block can be cached in.
const WAYS: usize = 4;

/// Size of the cached data once every slot is in use.
const CAPACITY_BYTES: u32 = 4 * 1024 * 1024;

/// Most bytes read at once.
const MAX_BYTES_PER_READ: u32 = 128 * 1024;

/// Place for a single block in the cache.
struct Slot {
    /// Absolute block index within the filesystem. A slot that holds no
    /// block yet carries an index no filesystem block has: block 0 is a
    /// real block (its second kilobyte is the superblock on volumes
    /// with blocks larger than 1 KiB) and must be read, not answered by
    /// an empty slot.
    block_index: FsBlockIndex,

    /// When the block was last asked for, on the clock of the cache.
    last_used: u64,

    /// Block data. Empty until the slot holds its first block, then
    /// always as long as a filesystem block.
    data: Box<[u8]>,
}

/// Set-associative block cache.
///
/// Every block belongs to one set of [`WAYS`] slots, and neighboring
/// blocks belong to neighboring sets. A lookup compares the few slots
/// of one set, and the least recently used slot of the set makes room
/// for a new block.
///
/// Slots allocate their data when they are first filled, so opening a
/// filesystem to read a single file costs a few blocks of memory, while
/// a walk over all of it keeps [`CAPACITY_BYTES`] of metadata.
///
/// Depending on the underlying data source, a single read of N blocks
/// can be much more efficient than N reads of one block. Misses that
/// continue where the last read ended (an inode table or a large
/// directory read in order) double the number of blocks read at once.
/// Any other miss reads as little as the source allows.
pub(crate) struct BlockCache {
    /// The slots, set by set.
    slots: Vec<Slot>,

    /// Number of sets.
    num_sets: u64,

    /// Incremented by each lookup.
    clock: u64,

    /// Index of the block right after the last one read.
    next_block: FsBlockIndex,

    /// Number of blocks in the last read.
    last_read_blocks: u32,

    /// Minimum number of blocks in a read.
    min_blocks_per_read: u32,

    /// Maximum number of blocks in a read.
    max_blocks_per_read: u32,

    /// Contiguous buffer for reads of more than one block.
    read_buf: Vec<u8>,

    /// File system block size.
    block_size: BlockSize,

    /// Total number of blocks in the filesystem.
    ///
    /// This is used to ensure that when reading multiple blocks we
    /// don't go past the end of the filesystem.
    num_fs_blocks: u64,
}

impl BlockCache {
    /// Create a block cache with sensible defaults for a source that is
    /// best read `min_read_len` bytes at a time.
    pub(crate) fn new(block_size: BlockSize, num_fs_blocks: u64, min_read_len: u32) -> Self {
        Self::with_opts(CacheOpts::new(block_size, min_read_len), num_fs_blocks)
    }

    /// Create a block cache with control over the number of sets and the
    /// read size.
    fn with_opts(opts: CacheOpts, num_fs_blocks: u64) -> Self {
        // The blocks of one read must not compete for the same slots.
        assert!(opts.max_blocks_per_read <= opts.num_sets);

        let num_slots = usize_from_u32(opts.num_sets).checked_mul(WAYS).unwrap();
        Self {
            slots: (0..num_slots)
                .map(|_| Slot {
                    block_index: FsBlockIndex::MAX,
                    last_used: 0,
                    data: Box::default(),
                })
                .collect(),
            num_sets: u64::from(opts.num_sets),
            clock: 0,
            next_block: FsBlockIndex::MAX,
            last_read_blocks: opts.min_blocks_per_read,
            min_blocks_per_read: opts.min_blocks_per_read,
            max_blocks_per_read: opts.max_blocks_per_read,
            read_buf: Vec::new(),
            block_size: opts.block_size,
            num_fs_blocks,
        }
    }

    /// Get the number of blocks to read for a miss of `block_index`.
    ///
    /// This never goes past the end of the filesystem.
    ///
    /// # Preconditions
    ///
    /// `block_index` must be less than `num_fs_blocks`.
    fn num_blocks_to_read(&self, block_index: FsBlockIndex) -> u32 {
        assert!(block_index < self.num_fs_blocks);

        // A read that skips a few blocks is still in order.
        let in_order = block_index
            .checked_sub(self.next_block)
            .is_some_and(|skipped| skipped <= u64::from(self.last_read_blocks));
        let wanted = if in_order {
            self.last_read_blocks
                .saturating_mul(2)
                .min(self.max_blocks_per_read)
        } else {
            self.min_blocks_per_read
        };

        let remaining = self.num_fs_blocks.saturating_sub(block_index);
        u32::try_from(remaining).map_or(wanted, |remaining| remaining.min(wanted))
    }

    /// Range of the slots `block_index` can be cached in.
    fn set(&self, block_index: FsBlockIndex) -> core::ops::Range<usize> {
        // OK to unwrap: the remainder is less than the number of sets,
        // and the number of slots fits in a `usize`.
        let start = usize::try_from(block_index.checked_rem(self.num_sets).unwrap())
            .unwrap()
            .checked_mul(WAYS)
            .unwrap();
        start..start.checked_add(WAYS).unwrap()
    }

    /// Get the slot that holds `block_index`.
    fn find(&self, block_index: FsBlockIndex) -> Option<usize> {
        self.set(block_index)
            .find(|&slot| self.slots[slot].block_index == block_index)
    }

    /// Get the slot to put `block_index` in: the one that holds it, or
    /// else the least recently used one of its set.
    fn slot_to_fill(&self, block_index: FsBlockIndex) -> usize {
        self.find(block_index).unwrap_or_else(|| {
            // OK to unwrap: a set is never empty.
            self.set(block_index)
                .min_by_key(|&slot| self.slots[slot].last_used)
                .unwrap()
        })
    }

    /// Get the data of block `block_index`, reading it into the cache if
    /// it is not already present.
    ///
    /// `read` fills a buffer with the blocks starting at the given
    /// index. It is called for the requested block and possibly some of
    /// the following ones. If those can't be read together, it is called
    /// again for the requested block alone.
    ///
    /// # Preconditions
    ///
    /// `block_index` must be less than `num_fs_blocks`.
    pub(crate) fn get_or_read<F>(
        &mut self,
        block_index: FsBlockIndex,
        mut read: F,
    ) -> Result<&[u8], Ext4Error>
    where
        F: FnMut(&mut [u8]) -> Result<(), Ext4Error>,
    {
        assert!(block_index < self.num_fs_blocks);

        self.clock = self.clock.wrapping_add(1);
        let slot = match self.find(block_index) {
            Some(slot) => slot,
            None => {
                let mut num_blocks = self.num_blocks_to_read(block_index);
                if num_blocks > 1 && !self.read_ahead(block_index, num_blocks, &mut read) {
                    num_blocks = 1;
                }
                let slot = self.slot_to_fill(block_index);
                if num_blocks == 1 {
                    self.read_slot(slot, block_index, &mut read)?;
                }
                // OK to unwrap: the blocks read are within the
                // filesystem, whose size fits in a `u64`.
                self.next_block = block_index.checked_add(u64::from(num_blocks)).unwrap();
                self.last_read_blocks = num_blocks;
                slot
            }
        };
        self.slots[slot].last_used = self.clock;
        Ok(&self.slots[slot].data)
    }

    /// Read the single block `block_index` into `slot`.
    fn read_slot<F>(
        &mut self,
        slot: usize,
        block_index: FsBlockIndex,
        read: &mut F,
    ) -> Result<(), Ext4Error>
    where
        F: FnMut(&mut [u8]) -> Result<(), Ext4Error>,
    {
        let slot = &mut self.slots[slot];
        if slot.data.is_empty() {
            slot.data = vec![0; self.block_size.to_usize()].into_boxed_slice();
        }
        // A failed read can leave anything in the buffer.
        slot.block_index = FsBlockIndex::MAX;
        read(&mut slot.data)?;
        slot.block_index = block_index;
        Ok(())
    }

    /// Read `num_blocks` blocks starting at `block_index` into the
    /// cache. Returns false if they can't be read together.
    fn read_ahead<F>(&mut self, block_index: FsBlockIndex, num_blocks: u32, read: &mut F) -> bool
    where
        F: FnMut(&mut [u8]) -> Result<(), Ext4Error>,
    {
        let block_size = self.block_size.to_usize();
        // OK to unwrap: at most `MAX_BYTES_PER_READ`, or one block.
        let num_bytes = usize_from_u32(num_blocks).checked_mul(block_size).unwrap();
        let mut buffer = core::mem::take(&mut self.read_buf);
        if buffer.len() < num_bytes {
            buffer.resize(num_bytes, 0);
        }
        let complete = read(&mut buffer[..num_bytes]).is_ok();
        if complete {
            for (block_index, data) in
                (block_index..).zip(buffer[..num_bytes].chunks_exact(block_size))
            {
                let slot = self.slot_to_fill(block_index);
                let slot = &mut self.slots[slot];
                if slot.data.is_empty() {
                    slot.data = data.into();
                } else {
                    slot.data.copy_from_slice(data);
                }
                slot.block_index = block_index;
                slot.last_used = self.clock;
            }
        }
        self.read_buf = buffer;
        complete
    }
}

#[derive(Debug, PartialEq)]
struct CacheOpts {
    block_size: BlockSize,
    min_blocks_per_read: u32,
    max_blocks_per_read: u32,
    num_sets: u32,
}

impl CacheOpts {
    /// Create `CacheOpts` with sensible values based on the block size.
    fn new(block_size: BlockSize, min_read_len: u32) -> Self {
        // OK to unwrap: `WAYS` is a small constant.
        let ways = u32::try_from(WAYS).unwrap();
        // Ensure that at least one block can be cached and read,
        // whatever its size.
        let num_sets = 1.max(
            (CAPACITY_BYTES / block_size.to_nz_u32())
                .checked_div(ways)
                .unwrap(),
        );
        let max_blocks_per_read = (MAX_BYTES_PER_READ / block_size.to_nz_u32()).clamp(1, num_sets);

        Self {
            block_size,
            min_blocks_per_read: (min_read_len / block_size.to_nz_u32())
                .clamp(1, max_blocks_per_read),
            max_blocks_per_read,
            num_sets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CorruptKind;

    /// Convert block size in bytes to a `BlockSize`.
    fn get_block_size(sz: u32) -> BlockSize {
        let bs = BlockSize::from_superblock_value(sz.ilog2() - 10).unwrap();
        assert_eq!(bs.to_u32(), sz);
        bs
    }

    #[test]
    fn test_cache_opts() {
        for (block_size, min_read_len, min_blocks_per_read, max_blocks_per_read, num_sets) in [
            (1024, 0, 1, 128, 1024),
            (4096, 0, 1, 32, 256),
            (4096, 32768, 8, 32, 256),
            (65536, 32768, 1, 2, 16),
            (65536, u32::MAX, 2, 2, 16),
        ] {
            let block_size = get_block_size(block_size);
            assert_eq!(
                CacheOpts::new(block_size, min_read_len),
                CacheOpts {
                    block_size,
                    min_blocks_per_read,
                    max_blocks_per_read,
                    num_sets,
                }
            );
        }
    }

    /// Cache over a source whose every block is filled with its index,
    /// along with the reads it did: `(first block, number of blocks)`.
    struct Fixture {
        cache: BlockCache,
        reads: Vec<(u64, usize)>,
        /// Blocks from here on can't be read.
        readable: u64,
    }

    impl Fixture {
        fn new(num_sets: u32, max_blocks_per_read: u32, num_fs_blocks: u64) -> Self {
            Self::with_min(num_sets, 1, max_blocks_per_read, num_fs_blocks)
        }

        fn with_min(
            num_sets: u32,
            min_blocks_per_read: u32,
            max_blocks_per_read: u32,
            num_fs_blocks: u64,
        ) -> Self {
            Self {
                cache: BlockCache::with_opts(
                    CacheOpts {
                        block_size: get_block_size(1024),
                        min_blocks_per_read,
                        max_blocks_per_read,
                        num_sets,
                    },
                    num_fs_blocks,
                ),
                reads: Vec::new(),
                readable: num_fs_blocks,
            }
        }

        /// Get a block, and check that it has the right content.
        fn get(&mut self, block_index: u64) -> Result<(), Ext4Error> {
            let (reads, readable) = (&mut self.reads, self.readable);
            let data = self.cache.get_or_read(block_index, |buf| {
                let num_blocks = buf.len() / 1024;
                reads.push((block_index, num_blocks));
                // Leave something behind when failing.
                buf.fill(0xff);
                if block_index + num_blocks as u64 > readable {
                    return Err(CorruptKind::TooManyBlocksInFile.into());
                }
                for (index, block) in (block_index..).zip(buf.chunks_exact_mut(1024)) {
                    block.fill(index as u8);
                }
                Ok(())
            })?;
            assert_eq!(data, [block_index as u8; 1024]);
            Ok(())
        }
    }

    /// Every block, the first one included, is read once and then
    /// answered from the cache.
    #[test]
    fn test_reads_each_block_once() {
        let mut fixture = Fixture::new(8, 1, 32);
        for _ in 0..3 {
            for block_index in 0..32 {
                fixture.get(block_index).unwrap();
            }
        }
        assert_eq!(
            fixture.reads,
            (0..32).map(|block| (block, 1)).collect::<Vec<_>>()
        );
    }

    /// Misses in order read more and more blocks at once, up to the
    /// limit and the end of the filesystem. A miss elsewhere reads a
    /// single block.
    #[test]
    fn test_read_ahead() {
        let mut fixture = Fixture::new(16, 4, 18);
        for block_index in 0..18 {
            fixture.get(block_index).unwrap();
        }
        assert_eq!(
            fixture.reads,
            [(0, 1), (1, 2), (3, 4), (7, 4), (11, 4), (15, 3)]
        );

        let mut fixture = Fixture::new(16, 4, 64);
        // Skipping a few blocks is still in order.
        for block_index in [20, 21, 24, 30, 9, 50, 49] {
            fixture.get(block_index).unwrap();
        }
        assert_eq!(
            fixture.reads,
            [(20, 1), (21, 2), (24, 4), (30, 4), (9, 1), (50, 1), (49, 1)]
        );

        // A source that prefers larger reads never sees smaller ones,
        // except at the end.
        let mut fixture = Fixture::with_min(16, 3, 8, 64);
        for block_index in [20, 21, 23, 50, 40, 62] {
            fixture.get(block_index).unwrap();
        }
        assert_eq!(fixture.reads, [(20, 3), (23, 6), (50, 3), (40, 3), (62, 2)]);
    }

    /// The least recently used block of a set makes room.
    #[test]
    fn test_eviction() {
        let mut fixture = Fixture::new(2, 1, 64);
        // Even blocks belong to one set, odd ones to the other.
        for block_index in [0, 2, 4, 6, 1] {
            fixture.get(block_index).unwrap();
        }
        fixture.get(0).unwrap();
        fixture.reads.clear();
        // This takes the place of block 2.
        fixture.get(8).unwrap();
        for block_index in [0, 4, 6, 8, 1] {
            fixture.get(block_index).unwrap();
        }
        assert_eq!(fixture.reads, [(8, 1)]);
        fixture.get(2).unwrap();
        assert_eq!(fixture.reads, [(8, 1), (2, 1)]);
    }

    /// Blocks past the end of a truncated source don't keep the ones
    /// before it from being read.
    #[test]
    fn test_unreadable_blocks() {
        let mut fixture = Fixture::new(16, 8, 64);
        fixture.readable = 6;
        for block_index in 0..6 {
            fixture.get(block_index).unwrap();
        }
        assert_eq!(fixture.reads, [(0, 1), (1, 2), (3, 4), (3, 1), (4, 2)]);

        // An error is returned, and what the failed read left behind is
        // not taken for the block.
        assert_eq!(
            fixture.get(6).unwrap_err(),
            CorruptKind::TooManyBlocksInFile
        );
        fixture.readable = 64;
        fixture.get(6).unwrap();
        for block_index in 0..6 {
            fixture.get(block_index).unwrap();
        }
    }
}
