//! Replaying the log of a filesystem that was not unmounted.
//!
//! The kernel writes the blocks a transaction changed to the log first, and to
//! their place in the filesystem some time later. Mounting the filesystem
//! after a crash makes up for what is missing. Since this library does not
//! write, it finds out which blocks that would change, and where in the log
//! their data is.

use crate::Ext4;
use crate::block_index::FsBlockIndex;
use crate::error::{CorruptKind, Ext4Error};
use crate::inode::{Inode, InodeIndex};
use crate::iters::file_blocks::FileBlocks;
use crate::journal::layout::{JournalChecksums, JournalControlBlock, JournalLayout, JournalTag};
use crate::journal::{Journal, ReplayedBlock};
use crate::reader::MemIoError;
use crate::util::{read_u32be, usize_from_u32};
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

/// Checksum over the blocks of a transaction.
static TRANSACTION_CHECKSUM: crc::Crc<u32> = crc::Crc::<u32>::new(&crc::CRC_32_MPEG_2);

/// Replay the log of the journal that `inode` holds.
///
/// # Errors
///
/// An error is returned if the journal is damaged in a way that leaves
/// nothing to replay, or if it can't be read.
pub(super) fn replay(fs: &Ext4, inode: InodeIndex) -> Result<Journal, Ext4Error> {
    Log::open(fs, inode)?.replay()
}

/// Copy of a filesystem block in the log.
#[derive(Clone, Copy)]
struct LoggedBlock {
    tag: JournalTag,

    /// Number of transactions before the one that logged the block.
    transaction: u32,

    /// Block of the journal that holds the copy.
    position: u32,
}

struct Log<'a> {
    fs: &'a Ext4,
    layout: JournalLayout,

    /// Absolute index of each block of the journal.
    blocks: Vec<FsBlockIndex>,

    /// Why some of the log could not be used.
    problem: Option<Ext4Error>,
}

impl<'a> Log<'a> {
    fn open(fs: &'a Ext4, inode: InodeIndex) -> Result<Self, Ext4Error> {
        let inode = Inode::read(fs, inode)?;
        let mut file_blocks = FileBlocks::new(fs.clone(), &inode)?;

        let superblock_index = file_blocks.next().ok_or(CorruptKind::JournalSize)??;
        let mut superblock = vec![0; fs.0.superblock.block_size.to_usize()];
        if !read_block(fs, superblock_index, &mut superblock)? {
            return Err(CorruptKind::JournalTruncated.into());
        }
        let layout = JournalLayout::from_superblock(&superblock, inode.file_size_in_blocks())?;
        layout.check_superblock(&superblock)?;

        let blocks = core::iter::once(Ok(superblock_index))
            .chain(file_blocks)
            .take(usize_from_u32(layout.log_blocks().end))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            fs,
            layout,
            blocks,
            problem: None,
        })
    }

    /// Read a block of the journal. Returns false if it doesn't exist.
    fn read(&self, position: u32, block: &mut [u8]) -> Result<bool, Ext4Error> {
        match self.blocks.get(usize_from_u32(position)) {
            Some(block_index) => read_block(self.fs, *block_index, block),
            None => Ok(false),
        }
    }

    fn replay(mut self) -> Result<Journal, Ext4Error> {
        let mut logged = self.committed_blocks()?;

        // Of the copies of a block, the newest one counts.
        logged.sort_by_key(|copy| copy.tag.block_index);
        let mut blocks: Vec<&[LoggedBlock]> = logged
            .chunk_by(|left, right| left.tag.block_index == right.tag.block_index)
            .collect();

        // Go through the log in order.
        blocks.sort_unstable_by_key(|copies| copies.last().map(|copy| copy.position));
        let mut data = vec![0; self.fs.0.superblock.block_size.to_usize()];
        for copies in &mut blocks {
            while let Some((copy, older_copies)) = copies.split_last() {
                if self.is_intact(copy, &mut data)? {
                    break;
                }
                // Keep the version before the damaged one.
                self.problem = Some(CorruptKind::JournalDataBlock.into());
                *copies = older_copies;
            }
        }

        let mut blocks: Vec<ReplayedBlock> = blocks
            .into_iter()
            .filter_map(|copies| {
                let copy = copies.last()?;
                Some(ReplayedBlock {
                    block_index: copy.tag.block_index,
                    copy_index: *self.blocks.get(usize_from_u32(copy.position))?,
                    is_escaped: copy.tag.is_escaped,
                })
            })
            .collect();
        blocks.sort_unstable_by_key(|block| block.block_index);
        Ok(Journal {
            blocks,
            problem: self.problem,
        })
    }

    /// Whether the data of a copy can be used, which is read into `data` if
    /// there is a checksum to compare it with.
    fn is_intact(&self, copy: &LoggedBlock, data: &mut [u8]) -> Result<bool, Ext4Error> {
        if self.layout.has_block_checksums() {
            let sequence = self.layout.sequence().wrapping_add(copy.transaction);
            return Ok(self.read(copy.position, data)?
                && self.layout.is_data_intact(&copy.tag, sequence, data));
        }
        let fs_blocks = 1..self.fs.0.superblock.blocks_count;
        Ok(self
            .blocks
            .get(usize_from_u32(copy.position))
            .is_some_and(|block_index| fs_blocks.contains(block_index)))
    }

    /// Follow the log from its start to the last complete transaction. The
    /// result has every copy in it that was not revoked, oldest first.
    fn committed_blocks(&mut self) -> Result<Vec<LoggedBlock>, Ext4Error> {
        let mut committed: Vec<LoggedBlock> = Vec::new();
        // For each revoked block, the last transaction that revoked it.
        let mut revocations: BTreeMap<FsBlockIndex, u32> = BTreeMap::new();

        // The transaction that the log is currently in.
        let mut transaction: u32 = 0;
        let mut logged = Vec::new();
        let mut revoked = Vec::new();
        let mut checksum = TRANSACTION_CHECKSUM.digest();

        let block_size = self.fs.0.superblock.block_size.to_usize();
        let mut block = vec![0; block_size];
        let mut data = vec![0; block_size];
        let mut position = self.layout.start_block();
        let mut remaining = self.layout.log_blocks().len();
        if !self.layout.log_blocks().contains(&position) {
            // There is nothing to replay.
            return Ok(committed);
        }
        'log: loop {
            if !self.read(position, &mut block)? {
                self.problem = Some(CorruptKind::JournalTruncated.into());
                break;
            }
            // The log ends where the next transaction is missing or cut off.
            // What comes there is data, or left over from an earlier round.
            let Some(control) = self.layout.control_block(&block) else {
                break;
            };
            let span = control.span();
            let sequence = self.layout.sequence().wrapping_add(transaction);
            if control.sequence() != sequence
                || !self.layout.is_control_block_intact(&control, &block)
            {
                break;
            }
            // A transaction can't be longer than the log.
            match remaining.checked_sub(usize_from_u32(span)) {
                Some(rest) => remaining = rest,
                None => break,
            }

            match control {
                JournalControlBlock::Descriptor { tags, .. } => {
                    let positions = (1..).map(|steps| self.layout.advance(position, steps));
                    if self.layout.checksums() == JournalChecksums::Transactions {
                        checksum.update(&block);
                        for position in positions.clone().take(tags.len()) {
                            if !self.read(position, &mut data)? {
                                self.problem = Some(CorruptKind::JournalTruncated.into());
                                break 'log;
                            }
                            checksum.update(&data);
                        }
                    }
                    logged.extend(tags.into_iter().zip(positions).map(|(tag, position)| {
                        LoggedBlock {
                            tag,
                            transaction,
                            position,
                        }
                    }));
                }
                JournalControlBlock::Revocation { blocks, .. } => revoked.extend(blocks),
                JournalControlBlock::Commit { .. } => {
                    let checksum = core::mem::replace(&mut checksum, TRANSACTION_CHECKSUM.digest());
                    if self.layout.checksums() == JournalChecksums::Transactions
                        && !has_transaction_checksum(&block, checksum.finalize())
                    {
                        break;
                    }
                    committed.append(&mut logged);
                    revocations.extend(revoked.drain(..).map(|block| (block, transaction)));
                    transaction = transaction.wrapping_add(1);
                }
            }
            position = self.layout.advance(position, span);
        }

        // A block that was freed can belong to a file by now, whose data is not
        // in the log. Revoking it concerns its copies in the same transaction
        // and in earlier ones.
        committed.retain(|copy| {
            revocations
                .get(&copy.tag.block_index)
                .is_none_or(|transaction| copy.transaction > *transaction)
        });
        Ok(committed)
    }
}

/// Read the filesystem block `block_index`. Returns false if it lies outside of
/// the filesystem or of the source, which can be cut off.
fn read_block(fs: &Ext4, block_index: FsBlockIndex, block: &mut [u8]) -> Result<bool, Ext4Error> {
    match fs.read_from_block(block_index, 0, block) {
        Ok(()) => Ok(true),
        Err(Ext4Error::Io(err)) if !err.is::<MemIoError>() => Err(Ext4Error::Io(err)),
        Err(_) => Ok(false),
    }
}

/// Whether a commit block has the `checksum` of its transaction, or none.
fn has_transaction_checksum(block: &[u8], checksum: u32) -> bool {
    const TYPE_CRC32: u8 = 1;
    match (block[12], block[13], read_u32be(block, 16)) {
        (0, 0, 0) => true,
        (TYPE_CRC32, 4, expected) => checksum == expected,
        _ => false,
    }
}
