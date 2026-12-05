//! How a journal (jbd2) is written.
//!
//! The journal is a file. Its first block holds the journal superblock, and
//! the blocks behind it are the log: a ring that transactions are written to
//! one after another. A transaction consists of descriptor blocks, each
//! followed by the data blocks it describes, revocation blocks, and a commit
//! block at its end. Everything but the data blocks is called a control block
//! here.
//!
//! Note: ext4 is all little-endian, except for the journal, which is all
//! big-endian.

use crate::checksum::Checksum;
use crate::error::{CorruptKind, Ext4Error, IncompatibleKind};
use crate::util::{read_u32be, u64_from_hilo, usize_from_u32};
use alloc::vec::Vec;
use bitflags::bitflags;
use core::ops::Range;

// Types of control blocks.
const TYPE_DESCRIPTOR: u32 = 1;
const TYPE_COMMIT: u32 = 2;
const TYPE_SUPERBLOCK_V1: u32 = 3;
const TYPE_SUPERBLOCK_V2: u32 = 4;
const TYPE_REVOCATION: u32 = 5;

/// Size in bytes of the journal superblock. (Note that the underlying block
/// size may be larger.)
const SUPERBLOCK_SIZE: usize = 1024;

/// Size in bytes of the magic, type and sequence number of a control block.
const HEADER_SIZE: usize = 12;

/// Offset of the block numbers in a revocation block. Their size in bytes,
/// with everything in front of them, comes right before.
const REVOCATION_TABLE_OFFSET: usize = 16;

/// Offset of the checksum in a commit block.
const COMMIT_CHECKSUM_OFFSET: usize = 16;

/// Size in bytes of the fields of a commit block. The rest is zero.
const COMMIT_SIZE: usize = 64;

/// Most blocks a journal has: mke2fs does not make larger ones.
const MAX_BLOCKS: u32 = 10_240_000;

/// Number of blocks set aside for fast commits if the superblock does not
/// give it.
const DEFAULT_FAST_COMMIT_BLOCKS: u32 = 256;

const CHECKSUM_TYPE_CRC32C: u8 = 4;

bitflags! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct JournalFeatures: u32 {
        const BLOCK_REVOCATIONS = 0x1;
        const IS_64BIT = 0x2;
        const ASYNC_COMMITS = 0x4;
        const CHECKSUM_V2 = 0x8;
        const CHECKSUM_V3 = 0x10;
        const FAST_COMMITS = 0x20;
    }
}

bitflags! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct TagFlags: u32 {
        const ESCAPED = 0x1;
        const UUID_OMITTED = 0x2;
        const DELETED = 0x4;
        const LAST_TAG = 0x8;
    }
}

/// What a journal has checksums of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JournalChecksums {
    None,

    /// One CRC32 for the descriptor and data blocks of a transaction, kept
    /// in its commit block.
    Transactions,

    /// CRC32C of every block. Tags have room for the lower half of the one
    /// of their data block.
    BlocksV2,

    /// CRC32C of every block.
    BlocksV3,
}

/// Where a journal keeps its log, and how the log is written.
#[derive(Clone, Debug)]
pub struct JournalLayout {
    block_size: u32,
    log_blocks: Range<u32>,
    start_block: u32,
    sequence: u32,
    features: JournalFeatures,
    checksums: JournalChecksums,

    /// CRC32C of the journal's UUID.
    checksum_seed: u32,
}

impl JournalLayout {
    /// First bytes of every control block. A data block that starts with them
    /// is stored with zeroes in their place, and its tag says so.
    pub const MAGIC: [u8; 4] = 0xc03b_3998_u32.to_be_bytes();

    /// Read the layout from the first block of a journal that has
    /// `num_blocks` blocks.
    ///
    /// # Errors
    ///
    /// An error is returned if the block does not describe a log. Checksums
    /// and features that this library does not know are not errors.
    pub fn from_superblock(block: &[u8], num_blocks: u32) -> Result<Self, Ext4Error> {
        if block.len() < SUPERBLOCK_SIZE || !block.starts_with(&Self::MAGIC) {
            return Err(CorruptKind::JournalMagic.into());
        }
        let has_features = match read_u32be(block, 0x4) {
            TYPE_SUPERBLOCK_V1 => false,
            TYPE_SUPERBLOCK_V2 => true,
            other => return Err(IncompatibleKind::JournalSuperblockType(other).into()),
        };
        let feature_bits = |offset| {
            if has_features {
                read_u32be(block, offset)
            } else {
                0
            }
        };
        let features = JournalFeatures::from_bits_retain(feature_bits(0x28));

        let block_size = read_u32be(block, 0xc);
        if usize_from_u32(block_size) != block.len() {
            return Err(CorruptKind::JournalBlockSize.into());
        }

        // The blocks for fast commits are at the end of the journal.
        let fast_commit_blocks = match read_u32be(block, 0x54) {
            _ if !features.contains(JournalFeatures::FAST_COMMITS) => 0,
            0 => DEFAULT_FAST_COMMIT_BLOCKS,
            blocks => blocks,
        };
        let end_block = match read_u32be(block, 0x10) {
            0 => num_blocks,
            blocks => blocks.min(num_blocks),
        }
        .saturating_sub(fast_commit_blocks);
        let log_blocks = read_u32be(block, 0x14)..end_block;
        if log_blocks.start == 0 || log_blocks.is_empty() || end_block > MAX_BLOCKS {
            return Err(CorruptKind::JournalSize.into());
        }

        let mut checksum = Checksum::new();
        checksum.update(&block[0x30..0x40]);

        Ok(Self {
            block_size,
            log_blocks,
            start_block: read_u32be(block, 0x1c),
            sequence: read_u32be(block, 0x18),
            features,
            checksums: if features.contains(JournalFeatures::CHECKSUM_V3) {
                JournalChecksums::BlocksV3
            } else if features.contains(JournalFeatures::CHECKSUM_V2) {
                JournalChecksums::BlocksV2
            } else if feature_bits(0x24) & 0x1 != 0 {
                JournalChecksums::Transactions
            } else {
                JournalChecksums::None
            },
            checksum_seed: checksum.finalize(),
        })
    }

    /// Check that the journal can be replayed. The `block` is the one the
    /// layout was read from.
    pub(super) fn check_superblock(&self, block: &[u8]) -> Result<(), Ext4Error> {
        let unknown = self.features.difference(JournalFeatures::all()).bits();
        if unknown != 0 {
            return Err(IncompatibleKind::UnsupportedJournalFeatures(unknown).into());
        }
        if self.has_block_checksums() {
            let checksum_type = block[0x50];
            if checksum_type != CHECKSUM_TYPE_CRC32C {
                return Err(IncompatibleKind::JournalChecksumType(checksum_type).into());
            }
            if !has_checksum(!0, &block[..SUPERBLOCK_SIZE], 0xfc) {
                return Err(CorruptKind::JournalSuperblockChecksum.into());
            }
        }
        Ok(())
    }

    /// Size in bytes of the journal's blocks.
    #[must_use]
    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    /// The blocks of the log. Like all block numbers of a journal they count
    /// from its superblock.
    #[must_use]
    pub fn log_blocks(&self) -> Range<u32> {
        self.log_blocks.clone()
    }

    /// The block of the log where replaying starts, or zero if there is
    /// nothing to replay.
    #[must_use]
    pub fn start_block(&self) -> u32 {
        self.start_block
    }

    /// Sequence number of the first transaction to replay, or of the next one
    /// to be written if there is nothing to replay.
    #[must_use]
    pub fn sequence(&self) -> u32 {
        self.sequence
    }

    /// The block of the log that comes `steps` after `block`. The end of the
    /// log continues at its start.
    #[must_use]
    pub fn advance(&self, block: u32, steps: u32) -> u32 {
        let Range { start, end } = self.log_blocks;
        // Both the number of blocks and the offset are at most `MAX_BLOCKS`.
        let num_blocks = end.saturating_sub(start);
        let offset = block
            .saturating_sub(start)
            .saturating_add(steps.checked_rem(num_blocks).unwrap_or(0));
        start.saturating_add(offset.checked_rem(num_blocks).unwrap_or(0))
    }

    /// Read the control block in `block`. Returns `None` for a data block.
    #[must_use]
    pub fn control_block(&self, block: &[u8]) -> Option<JournalControlBlock> {
        if block.len() < HEADER_SIZE || !block.starts_with(&Self::MAGIC) {
            return None;
        }
        let sequence = read_u32be(block, 0x8);
        match read_u32be(block, 0x4) {
            TYPE_DESCRIPTOR => Some(JournalControlBlock::Descriptor {
                sequence,
                tags: self.tags(block),
            }),
            TYPE_REVOCATION => Some(JournalControlBlock::Revocation {
                sequence,
                blocks: self.revoked_blocks(block)?,
            }),
            TYPE_COMMIT => Some(JournalControlBlock::Commit { sequence }),
            // Copies of the superblock, and types that don't exist.
            _ => None,
        }
    }

    /// Read the tags of a descriptor block.
    fn tags(&self, block: &[u8]) -> Vec<JournalTag> {
        let tag_size = self.tag_size();
        let mut tags = Vec::new();
        let mut bytes = self
            .without_checksum(block)
            .get(HEADER_SIZE..)
            .unwrap_or_default();
        while let Some((tag, rest)) = bytes.split_at_checked(tag_size) {
            let word = read_u32be(tag, 4);
            // The flags share the second word with the checksum, unless that
            // takes a word of its own.
            let (flags, checksum) = if self.checksums == JournalChecksums::BlocksV3 {
                (word, read_u32be(tag, 12))
            } else {
                (word & 0xffff, word >> 16)
            };
            let flags = TagFlags::from_bits_retain(flags);
            let block_high = if self.features.contains(JournalFeatures::IS_64BIT) {
                read_u32be(tag, 8)
            } else {
                0
            };
            tags.push(JournalTag {
                block_index: u64_from_hilo(block_high, read_u32be(tag, 0)),
                checksum,
                is_escaped: flags.contains(TagFlags::ESCAPED),
            });
            if flags.contains(TagFlags::LAST_TAG) {
                break;
            }
            bytes = if flags.contains(TagFlags::UUID_OMITTED) {
                rest
            } else {
                rest.get(16..).unwrap_or_default()
            };
        }
        tags
    }

    /// Size in bytes of a tag, without the UUID that can follow it.
    fn tag_size(&self) -> usize {
        let is_64bit = self.features.contains(JournalFeatures::IS_64BIT);
        match (self.checksums, is_64bit) {
            (JournalChecksums::BlocksV3, _) => 16,
            (JournalChecksums::BlocksV2, true) => 14,
            (JournalChecksums::BlocksV2, false) => 10,
            (JournalChecksums::None | JournalChecksums::Transactions, true) => 12,
            (JournalChecksums::None | JournalChecksums::Transactions, false) => 8,
        }
    }

    /// Read the block numbers in a revocation block. Returns `None` if their
    /// size exceeds the block.
    fn revoked_blocks(&self, block: &[u8]) -> Option<Vec<u64>> {
        let end = usize_from_u32(read_u32be(
            block.get(..REVOCATION_TABLE_OFFSET)?,
            HEADER_SIZE,
        ));
        let table = self.without_checksum(block).get(..end)?;
        let table = table.get(REVOCATION_TABLE_OFFSET..).unwrap_or_default();
        Some(if self.features.contains(JournalFeatures::IS_64BIT) {
            let blocks = table.chunks_exact(8);
            blocks
                .map(|bytes| u64_from_hilo(read_u32be(bytes, 0), read_u32be(bytes, 4)))
                .collect()
        } else {
            let blocks = table.chunks_exact(4);
            blocks.map(|bytes| read_u32be(bytes, 0).into()).collect()
        })
    }

    pub(super) fn checksums(&self) -> JournalChecksums {
        self.checksums
    }

    pub(super) fn has_block_checksums(&self) -> bool {
        match self.checksums {
            JournalChecksums::BlocksV2 | JournalChecksums::BlocksV3 => true,
            JournalChecksums::None | JournalChecksums::Transactions => false,
        }
    }

    /// The part of a descriptor or revocation block that is not its checksum.
    fn without_checksum<'a>(&self, block: &'a [u8]) -> &'a [u8] {
        if self.has_block_checksums() {
            &block[..block.len().saturating_sub(size_of::<u32>())]
        } else {
            block
        }
    }

    /// Whether the checksum of a control block is right. One without a
    /// checksum passes.
    pub(super) fn is_control_block_intact(
        &self,
        control: &JournalControlBlock,
        block: &[u8],
    ) -> bool {
        if !self.has_block_checksums() {
            return true;
        }
        match control {
            JournalControlBlock::Descriptor { .. } | JournalControlBlock::Revocation { .. } => {
                let offset = self.without_checksum(block).len();
                has_checksum(self.checksum_seed, block, offset)
            }
            JournalControlBlock::Commit { .. } => {
                let is_intact =
                    |block: &[u8]| has_checksum(self.checksum_seed, block, COMMIT_CHECKSUM_OFFSET);
                is_intact(block) || {
                    // All that counts is in the first sector. The others may
                    // not have been written any more.
                    let mut written = block.to_vec();
                    written[COMMIT_SIZE..].fill(0);
                    is_intact(&written)
                }
            }
        }
    }

    /// Whether the `data` of the block that `tag` describes is right, for a
    /// journal that has checksums of its blocks.
    pub(super) fn is_data_intact(&self, tag: &JournalTag, sequence: u32, data: &[u8]) -> bool {
        let mut checksum = Checksum::with_seed(self.checksum_seed);
        checksum.update_u32_be(sequence);
        checksum.update(data);
        let checksum = checksum.finalize();
        if self.checksums == JournalChecksums::BlocksV2 {
            checksum & 0xffff == tag.checksum
        } else {
            checksum == tag.checksum
        }
    }
}

/// Whether a block has its own CRC32C at `offset`. It is calculated with zero
/// in that place.
fn has_checksum(seed: u32, block: &[u8], offset: usize) -> bool {
    let (before, rest) = block.split_at(offset);
    let (expected, after) = rest.split_at(size_of::<u32>());
    let mut checksum = Checksum::with_seed(seed);
    checksum.update(before);
    checksum.update_u32_be(0);
    checksum.update(after);
    checksum.finalize() == read_u32be(expected, 0)
}

/// A block of the log that is not a data block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JournalControlBlock {
    /// Describes the data blocks that follow it.
    Descriptor {
        /// Sequence number of the transaction.
        sequence: u32,
        /// One tag per data block.
        tags: Vec<JournalTag>,
    },

    /// Lists filesystem blocks whose copies must not be replayed, neither the
    /// ones in this transaction nor the ones in earlier transactions.
    Revocation {
        /// Sequence number of the transaction.
        sequence: u32,
        /// Indices of the filesystem blocks.
        blocks: Vec<u64>,
    },

    /// Ends a transaction. Without it, nothing of the transaction counts.
    Commit {
        /// Sequence number of the transaction.
        sequence: u32,
    },
}

impl JournalControlBlock {
    /// Sequence number of the transaction the block belongs to.
    #[must_use]
    pub fn sequence(&self) -> u32 {
        match self {
            Self::Descriptor { sequence, .. }
            | Self::Revocation { sequence, .. }
            | Self::Commit { sequence } => *sequence,
        }
    }

    /// Number of blocks of the log that this block and the data blocks it
    /// describes take.
    #[must_use]
    pub fn span(&self) -> u32 {
        let num_data_blocks = match self {
            // OK to unwrap: the tags fit in a block.
            Self::Descriptor { tags, .. } => u32::try_from(tags.len()).unwrap(),
            Self::Revocation { .. } | Self::Commit { .. } => 0,
        };
        num_data_blocks.saturating_add(1)
    }
}

/// What a descriptor block says about a data block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JournalTag {
    /// Index of the filesystem block the data belongs to.
    pub block_index: u64,

    /// Checksum of the data as it is stored in the journal, if the journal
    /// has checksums of its blocks.
    checksum: u32,

    /// Whether the block starts with the same bytes as a control block. The
    /// journal stores zeroes in their place.
    pub is_escaped: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First block of a journal with 2048 blocks, each of 1 KiB.
    fn superblock(compatible: u32, incompatible: u32) -> Vec<u8> {
        let mut block = vec![0; 1024];
        block[..4].copy_from_slice(&JournalLayout::MAGIC);
        for (offset, value) in [
            (0x4, TYPE_SUPERBLOCK_V2),
            (0xc, 1024),
            (0x10, 2048),
            (0x14, 1),
            (0x18, 123),
            (0x1c, 456),
            (0x24, compatible),
            (0x28, incompatible),
        ] {
            put(&mut block, offset, value);
        }
        block
    }

    fn put(block: &mut [u8], offset: usize, value: u32) {
        block[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn layout(incompatible: JournalFeatures) -> JournalLayout {
        JournalLayout::from_superblock(&superblock(0, incompatible.bits()), 2048).unwrap()
    }

    #[test]
    fn test_superblock() {
        let block = superblock(0, 0x12);
        let layout = JournalLayout::from_superblock(&block, 2048).unwrap();
        assert_eq!(
            (
                layout.block_size(),
                layout.log_blocks(),
                layout.start_block(),
                layout.sequence()
            ),
            (1024, 1..2048, 456, 123)
        );

        // Every journal format has its checksums.
        for (compatible, incompatible, checksums) in [
            (0, 0, JournalChecksums::None),
            (1, 0x2, JournalChecksums::Transactions),
            (0, 0x8, JournalChecksums::BlocksV2),
            (0, 0x12, JournalChecksums::BlocksV3),
        ] {
            let block = superblock(compatible, incompatible);
            let layout = JournalLayout::from_superblock(&block, 2048).unwrap();
            assert_eq!(layout.checksums(), checksums);
        }

        // The first version of the superblock has no features.
        let mut block = superblock(1, u32::MAX);
        put(&mut block, 4, TYPE_SUPERBLOCK_V1);
        let layout = JournalLayout::from_superblock(&block, 2048).unwrap();
        assert_eq!(layout.features, JournalFeatures::empty());
        assert_eq!(layout.checksums(), JournalChecksums::None);

        // The blocks for fast commits are not part of the log, and neither
        // are blocks the journal does not have.
        let mut block = superblock(0, JournalFeatures::FAST_COMMITS.bits());
        let log_blocks = |block: &[u8], num_blocks| {
            JournalLayout::from_superblock(block, num_blocks)
                .unwrap()
                .log_blocks()
        };
        assert_eq!(log_blocks(&block, 2048), 1..1792);
        put(&mut block, 0x54, 100);
        assert_eq!(log_blocks(&block, 2048), 1..1948);
        assert_eq!(log_blocks(&block, 1600), 1..1500);
    }

    #[test]
    fn test_invalid_superblock() {
        let error = |offset, value| {
            let mut block = superblock(0, 0x12);
            put(&mut block, offset, value);
            JournalLayout::from_superblock(&block, 2048).unwrap_err()
        };
        assert_eq!(error(0x0, 0), CorruptKind::JournalMagic);
        assert_eq!(error(0x4, 1), IncompatibleKind::JournalSuperblockType(1));
        assert_eq!(error(0xc, 4096), CorruptKind::JournalBlockSize);
        assert_eq!(error(0x14, 0), CorruptKind::JournalSize);
        assert_eq!(error(0x14, 2048), CorruptKind::JournalSize);
        assert_eq!(
            JournalLayout::from_superblock(&[], 2048).unwrap_err(),
            CorruptKind::JournalMagic
        );
        let mut block = superblock(0, 0);
        put(&mut block, 0x10, u32::MAX);
        assert_eq!(
            JournalLayout::from_superblock(&block, u32::MAX).unwrap_err(),
            CorruptKind::JournalSize
        );
    }

    #[test]
    fn test_check_superblock() {
        let check = |block: &[u8]| {
            JournalLayout::from_superblock(block, 2048)
                .unwrap()
                .check_superblock(block)
        };
        assert!(check(&superblock(0, 0x2f)).is_err());
        assert!(check(&superblock(0, 0x27)).is_ok());
        assert_eq!(
            check(&superblock(0, 0x1_0002)).unwrap_err(),
            IncompatibleKind::UnsupportedJournalFeatures(0x1_0000)
        );

        let mut block = superblock(0, 0x12);
        put(&mut block, 0x10, 0);
        put(&mut block, 0x14, 1);
        block[0x30..0x40].fill(0xab);
        assert_eq!(
            check(&block).unwrap_err(),
            IncompatibleKind::JournalChecksumType(0)
        );
        block[0x50] = CHECKSUM_TYPE_CRC32C;
        assert_eq!(
            check(&block).unwrap_err(),
            CorruptKind::JournalSuperblockChecksum
        );
        let mut checksum = Checksum::new();
        checksum.update(&block);
        put(&mut block, 0xfc, checksum.finalize());
        assert!(check(&block).is_ok());
    }

    #[test]
    fn test_advance() {
        let mut block = superblock(0, 0);
        put(&mut block, 0x10, 10);
        put(&mut block, 0x14, 4);
        let layout = JournalLayout::from_superblock(&block, 2048).unwrap();
        for (start, steps, expected) in [(4, 0, 4), (4, 5, 9), (9, 1, 4), (8, 3, 5), (7, 601, 8)] {
            assert_eq!(layout.advance(start, steps), expected);
        }
    }

    /// Checksums calculated by the kernel's rules for blocks of one byte.
    #[test]
    fn test_control_block_checksums() {
        let layout = JournalLayout {
            checksum_seed: {
                let mut checksum = Checksum::new();
                checksum.update(&[0; 16]);
                checksum.finalize()
            },
            ..layout(JournalFeatures::CHECKSUM_V3)
        };
        let descriptor = JournalControlBlock::Descriptor {
            sequence: 0,
            tags: Vec::new(),
        };
        let mut block = vec![0; 1024];
        assert!(!layout.is_control_block_intact(&descriptor, &block));
        block[1020..].copy_from_slice(&[0x74, 0xef, 0x0e, 0xf6]);
        assert!(layout.is_control_block_intact(&descriptor, &block));
        let revocation = JournalControlBlock::Revocation {
            sequence: 0,
            blocks: Vec::new(),
        };
        assert!(layout.is_control_block_intact(&revocation, &block));

        let commit = JournalControlBlock::Commit { sequence: 0 };
        let mut block = vec![0xab; 1024];
        assert!(!layout.is_control_block_intact(&commit, &block));
        block[16..20].copy_from_slice(&[0x66, 0x51, 0x5e, 0x6f]);
        assert!(layout.is_control_block_intact(&commit, &block));
        block[1023] = 1;
        assert!(!layout.is_control_block_intact(&commit, &block));
    }

    /// The sectors after the first one of a commit block may be missing.
    #[test]
    fn test_partly_written_commit_block() {
        let layout = layout(JournalFeatures::CHECKSUM_V3);
        let commit = JournalControlBlock::Commit { sequence: 9 };
        let mut block = vec![0; 1024];
        block[..4].copy_from_slice(&JournalLayout::MAGIC);
        put(&mut block, 4, TYPE_COMMIT);
        put(&mut block, 8, 9);
        let mut checksum = Checksum::with_seed(layout.checksum_seed);
        checksum.update(&block);
        put(&mut block, COMMIT_CHECKSUM_OFFSET, checksum.finalize());
        assert_eq!(layout.control_block(&block), Some(commit.clone()));
        assert!(layout.is_control_block_intact(&commit, &block));
        block[512..].fill(0x5a);
        assert!(layout.is_control_block_intact(&commit, &block));
        block[40] = 1;
        assert!(!layout.is_control_block_intact(&commit, &block));
    }

    /// Tags of every journal format, with and without a UUID.
    #[test]
    fn test_tags() {
        for (incompatible, tag_size) in [
            (JournalFeatures::empty(), 8),
            (JournalFeatures::IS_64BIT, 12),
            (JournalFeatures::CHECKSUM_V2, 10),
            (JournalFeatures::CHECKSUM_V2 | JournalFeatures::IS_64BIT, 14),
            (JournalFeatures::CHECKSUM_V3, 16),
            (JournalFeatures::CHECKSUM_V3 | JournalFeatures::IS_64BIT, 16),
        ] {
            let layout = layout(incompatible);
            let is_v3 = incompatible.contains(JournalFeatures::CHECKSUM_V3);
            let is_64bit = incompatible.contains(JournalFeatures::IS_64BIT);
            let mut block = vec![0; 1024];
            block[..4].copy_from_slice(&JournalLayout::MAGIC);
            put(&mut block, 4, TYPE_DESCRIPTOR);
            put(&mut block, 8, 7);
            let mut offset = HEADER_SIZE;
            for (index, flags) in [(0x1000, 0x2), (0x2000, 0x1), (0x3000, 0xa), (0x4000, 0x2)] {
                put(&mut block, offset, index);
                if is_v3 {
                    put(&mut block, offset + 4, flags);
                    put(&mut block, offset + 12, 0x1234_5678);
                } else {
                    put(&mut block, offset + 4, 0x5678_0000 | flags);
                }
                if is_64bit {
                    put(&mut block, offset + 8, 0xa);
                }
                offset += tag_size;
                if flags & 0x2 == 0 {
                    block[offset..offset + 16].fill(0xff);
                    offset += 16;
                }
            }
            let tag = |index: u64, is_escaped| JournalTag {
                block_index: index + if is_64bit { 0xa_0000_0000 } else { 0 },
                checksum: if is_v3 { 0x1234_5678 } else { 0x5678 },
                is_escaped,
            };
            let expected = JournalControlBlock::Descriptor {
                sequence: 7,
                tags: vec![tag(0x1000, false), tag(0x2000, true), tag(0x3000, false)],
            };
            assert_eq!(expected.sequence(), 7);
            assert_eq!(expected.span(), 4);
            assert_eq!(layout.control_block(&block), Some(expected));
        }
    }

    /// Without a last tag, the tags end with the block, in front of its
    /// checksum.
    #[test]
    fn test_tags_fill_the_block() {
        for (incompatible, expected) in [
            (JournalFeatures::CHECKSUM_V3, 1 + (1024 - 12 - 4) / 16),
            (JournalFeatures::empty(), 1 + (1024 - 12) / 8),
        ] {
            let mut block = vec![0; 1024];
            block[..4].copy_from_slice(&JournalLayout::MAGIC);
            put(&mut block, 4, TYPE_DESCRIPTOR);
            for offset in (HEADER_SIZE + 4..1024).step_by(4) {
                put(&mut block, offset, 0x2);
            }
            let control = layout(incompatible).control_block(&block).unwrap();
            assert_eq!(control.span(), expected);
        }
    }

    #[test]
    fn test_revoked_blocks() {
        let mut block = vec![0; 1024];
        block[..4].copy_from_slice(&JournalLayout::MAGIC);
        put(&mut block, 4, TYPE_REVOCATION);
        put(&mut block, 8, 7);
        // The size counts from the start of the block.
        put(&mut block, 12, 16 + 24);
        for (index, value) in (0..8).zip([0, 100, 0, 101, 1, 102, 0, 103]) {
            put(&mut block, 16 + index * 4, value);
        }
        let revoked = |incompatible, block: &[u8]| match layout(incompatible).control_block(block) {
            Some(JournalControlBlock::Revocation { blocks, .. }) => Some(blocks),
            _ => None,
        };
        assert_eq!(
            revoked(JournalFeatures::IS_64BIT, &block),
            Some(vec![100, 101, 0x1_0000_0066])
        );
        assert_eq!(
            revoked(JournalFeatures::empty(), &block),
            Some(vec![0, 100, 0, 101, 1, 102])
        );
        // No blocks at all.
        put(&mut block, 12, 0);
        assert_eq!(revoked(JournalFeatures::empty(), &block), Some(vec![]));
        // More than fits in front of the checksum.
        put(&mut block, 12, 1024);
        assert_eq!(revoked(JournalFeatures::CHECKSUM_V3, &block), None);
        assert!(revoked(JournalFeatures::empty(), &block).is_some());
    }

    #[test]
    fn test_data_checksum() {
        let data = [0x5a; 1024];
        for features in [JournalFeatures::CHECKSUM_V2, JournalFeatures::CHECKSUM_V3] {
            let layout = layout(features);
            let mut checksum = Checksum::with_seed(layout.checksum_seed);
            checksum.update(&[0, 0, 0, 9]);
            checksum.update(&data);
            let checksum = checksum.finalize();
            let tag = JournalTag {
                block_index: 1,
                checksum: if features == JournalFeatures::CHECKSUM_V2 {
                    checksum & 0xffff
                } else {
                    checksum
                },
                is_escaped: false,
            };
            assert!(layout.is_data_intact(&tag, 9, &data));
            assert!(!layout.is_data_intact(&tag, 10, &data));
            assert!(!layout.is_data_intact(&tag, 9, &data[1..]));
        }
    }

    #[test]
    fn test_data_is_not_a_control_block() {
        let layout = layout(JournalFeatures::empty());
        assert_eq!(layout.control_block(&[]), None);
        assert_eq!(layout.control_block(&[0; 1024]), None);
        // The superblock.
        assert_eq!(layout.control_block(&superblock(0, 0)), None);
    }
}
