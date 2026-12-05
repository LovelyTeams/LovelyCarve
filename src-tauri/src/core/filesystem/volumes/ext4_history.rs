//! Prior versions of ext4 metadata blocks kept in the jbd2 journal, indexed
//! by the filesystem block they belong to.
//!
//! [`Ext4JournalHistory`] is built once per volume from the committed
//! transactions of [`super::ext4_journal::scan`] and shared by every listing
//! of that volume (the evidence session caches it). It holds no block bytes:
//! a copy is read from the journal inode when a listing or a read needs it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crate::core::filesystem::tree::fs_tree::FsDataRun;
use crate::core::filesystem::volumes::ext4_journal::{Ext4Journal, JournalTransaction};
use crate::core::filesystem::volumes::ext4_recovery::{push_version, InodeVersion};

/// Time spent on reading copies of inode-table blocks one by one before all of
/// them are read in one pass instead, which takes about as long. A few listings
/// need a few copies; a walk comes back to the same ones for every directory.
const SINGLE_READS: Duration = Duration::from_millis(40);

/// One copy of a filesystem block in the journal.
///
/// A block whose newest version only the journal holds has an earlier version in
/// its place. If that is from before the first transaction in the log, it counts
/// as one more copy, of order 0 and journal block 0: the journal's own first
/// block never holds one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockCopy {
    /// Commit order of the transaction that logged the copy: the number of
    /// that transaction, oldest first, from 1. A higher order is newer.
    pub order: u32,
    pub sequence: u32,
    /// Journal-relative block holding the copy.
    pub journal_block: u32,
    /// The copy stores the block's first four bytes (the jbd2 magic) zeroed.
    pub escaped: bool,
}

/// The journal's copies of filesystem blocks, oldest first per block.
#[derive(Debug, Default)]
pub struct Ext4JournalHistory {
    block_size: u32,
    transactions: Vec<JournalTransaction>,
    /// The copies of every block, one block after the other.
    copies: Vec<BlockCopy>,
    /// The copied filesystem blocks, ascending, and where the copies of each
    /// start in `copies`.
    blocks: Vec<(u64, usize)>,
    /// `(journal block, index in copies)` of the newest copy written to each
    /// journal block, ascending.
    by_journal_block: Vec<(u32, usize)>,
    /// Where the journal inode's blocks are: journal-relative logical
    /// offsets mapped to backing offsets, ascending.
    journal_runs: Vec<FsDataRun>,
    /// Microseconds spent on reading copies of inode-table blocks one by one.
    single_reads: AtomicU64,
    /// The inode versions collected from all copies, or `None` when the copies
    /// could not all be read.
    collected: OnceLock<Option<InodeVersions>>,
}

impl Ext4JournalHistory {
    /// A history with no copies: the volume has no internal journal, or it
    /// could not be read.
    pub fn empty(block_size: u32) -> Self {
        Self {
            block_size,
            ..Self::default()
        }
    }

    /// Index the committed `transactions` (in commit order) of a journal
    /// whose blocks lie at `journal_runs`.
    pub fn new(
        block_size: u32,
        transactions: Vec<JournalTransaction>,
        journal_runs: Vec<FsDataRun>,
    ) -> Self {
        let mut copied: Vec<(u64, BlockCopy)> = transactions
            .iter()
            .zip(1u32..)
            .flat_map(|(transaction, order)| {
                transaction.blocks.iter().map(move |block| {
                    let copy = BlockCopy {
                        order,
                        sequence: transaction.sequence,
                        journal_block: block.journal_block,
                        escaped: block.escaped,
                    };
                    (block.fs_block, copy)
                })
            })
            .collect();
        // Stable: the copies of one block stay in commit order.
        copied.sort_by_key(|(fs_block, _)| *fs_block);
        let mut blocks: Vec<(u64, usize)> = Vec::new();
        for (index, (fs_block, _)) in copied.iter().enumerate() {
            if blocks.last().is_none_or(|(last, _)| last != fs_block) {
                blocks.push((*fs_block, index));
            }
        }
        // A newer transaction owns the journal block it was written to.
        let mut by_journal_block: Vec<(u32, usize)> = copied
            .iter()
            .enumerate()
            .map(|(index, (_, copy))| (copy.journal_block, index))
            .collect();
        by_journal_block.sort_by_key(|&(journal_block, index)| {
            (journal_block, std::cmp::Reverse(copied[index].1.order))
        });
        by_journal_block.dedup_by_key(|(journal_block, _)| *journal_block);
        Self {
            block_size,
            transactions,
            copies: copied.into_iter().map(|(_, copy)| copy).collect(),
            blocks,
            by_journal_block,
            journal_runs,
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    /// The copies of entry `index` of `blocks`.
    fn copies_of_entry(&self, index: usize) -> &[BlockCopy] {
        let start = self.blocks[index].1;
        let end = self
            .blocks
            .get(index + 1)
            .map_or(self.copies.len(), |(_, next)| *next);
        &self.copies[start..end]
    }

    /// Copies of filesystem block `fs_block`, oldest first.
    pub fn copies(&self, fs_block: u64) -> &[BlockCopy] {
        match self.blocks.binary_search_by_key(&fs_block, |entry| entry.0) {
            Ok(index) => self.copies_of_entry(index),
            Err(_) => &[],
        }
    }

    /// Every copied filesystem block, ascending, with its copies.
    pub fn copied_blocks(&self) -> impl Iterator<Item = (u64, &[BlockCopy])> {
        self.blocks
            .iter()
            .enumerate()
            .map(|(index, (fs_block, _))| (*fs_block, self.copies_of_entry(index)))
    }

    /// The newest copy of `fs_block` logged at or before commit `order`.
    pub fn copy_at(&self, fs_block: u64, order: u32) -> Option<BlockCopy> {
        self.copies_until(fs_block, order).last().copied()
    }

    /// Copies of `fs_block` logged at or before commit `order`, oldest first.
    pub fn copies_until(&self, fs_block: u64, order: u32) -> &[BlockCopy] {
        let copies = self.copies(fs_block);
        &copies[..copies.partition_point(|copy| copy.order <= order)]
    }

    /// The filesystem block and copy that journal block `journal_block`
    /// holds, if a committed transaction logged one there.
    pub fn copy_in_journal_block(&self, journal_block: u32) -> Option<(u64, BlockCopy)> {
        let found = self
            .by_journal_block
            .binary_search_by_key(&journal_block, |entry| entry.0)
            .ok()?;
        let index = self.by_journal_block[found].1;
        let owner = self
            .blocks
            .partition_point(|(_, start)| *start <= index)
            .checked_sub(1)?;
        Some((self.blocks[owner].0, self.copies[index]))
    }

    /// Where the journal inode's blocks are.
    pub fn journal_runs(&self) -> &[FsDataRun] {
        &self.journal_runs
    }

    /// The block revisions and revoke records, as the journal view lists them.
    pub fn journal(&self) -> Ext4Journal {
        Ext4Journal::from_transactions(self.block_size, &self.transactions)
    }

    /// Counts the time one copy of an inode-table block took to read.
    pub(crate) fn add_single_read(&self, time: Duration) {
        let micros = u64::try_from(time.as_micros()).unwrap_or(u64::MAX);
        self.single_reads.fetch_add(micros, Ordering::Relaxed);
    }

    /// The inode versions collected from all copies. `collect` does so once
    /// reading them one by one has taken long enough; until then, and when
    /// they cannot all be read, the copies a listing needs are to be read one
    /// by one.
    pub(crate) fn collected(
        &self,
        collect: impl FnOnce() -> Option<InodeVersions>,
    ) -> Option<&InodeVersions> {
        match self.collected.get() {
            Some(collected) => collected.as_ref(),
            None => {
                let spent = Duration::from_micros(self.single_reads.load(Ordering::Relaxed));
                if spent < SINGLE_READS {
                    return None;
                }
                self.collected.get_or_init(collect).as_ref()
            }
        }
    }
}

/// One inode version found in the journal.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FoundVersion {
    pub inode: u32,
    /// The inode number still belongs to the file it belonged to then.
    pub unchanged: bool,
    pub version: InodeVersion,
}

/// The journal versions of the inode numbers that a deleted file may have had,
/// oldest first per number (see [`push_version`] for the ones left out).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct InodeVersions {
    /// The inode numbers, ascending, and where the versions of each start.
    inodes: Vec<(u32, usize)>,
    versions: Vec<InodeVersion>,
    /// The inode-table blocks whose place has a version from before the log,
    /// ascending.
    earlier_tables: Vec<u64>,
}

impl InodeVersions {
    /// Index `found`, in any order.
    pub(crate) fn new(mut found: Vec<FoundVersion>, earlier_tables: Vec<u64>) -> Self {
        found.sort_unstable_by_key(|found| (found.inode, found.version.order));
        let mut inodes: Vec<(u32, usize)> = Vec::new();
        let mut versions: Vec<InodeVersion> = Vec::new();
        for found in found.chunk_by(|left, right| left.inode == right.inode) {
            if found.iter().all(|found| found.unchanged) {
                continue;
            }
            let first = versions.len();
            inodes.push((found[0].inode, first));
            for found in found {
                push_version(&mut versions, first, found.version);
            }
        }
        Self {
            inodes,
            versions,
            earlier_tables,
        }
    }

    /// Whether the place of inode-table block `table_block` has a version from
    /// before the log.
    pub(crate) fn has_earlier(&self, table_block: u64) -> bool {
        self.earlier_tables.binary_search(&table_block).is_ok()
    }

    /// The versions of inode `number`, oldest first. None when no deleted file
    /// can have had it.
    pub(crate) fn of(&self, number: u32) -> &[InodeVersion] {
        let Ok(index) = self.inodes.binary_search_by_key(&number, |entry| entry.0) else {
            return &[];
        };
        let start = self.inodes[index].1;
        let end = self
            .inodes
            .get(index + 1)
            .map_or(self.versions.len(), |(_, next)| *next);
        &self.versions[start..end]
    }
}

/// Backing offset of `length` bytes from journal block `journal_block` on, or
/// `None` when no one of the journal inode's `runs` (ascending) maps them all.
pub fn journal_block_offset(
    runs: &[FsDataRun],
    block_size: u32,
    journal_block: u32,
    length: usize,
) -> Option<u64> {
    let logical = u64::from(journal_block) * u64::from(block_size);
    let index = runs
        .partition_point(|run| run.logical_offset <= logical)
        .checked_sub(1)?;
    let run = &runs[index];
    let within = logical - run.logical_offset;
    (within + length as u64 <= run.length).then(|| run.physical_offset + within)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::filesystem::volumes::ext4_journal::LoggedBlock;

    fn transaction(sequence: u32, blocks: &[(u64, u32)]) -> JournalTransaction {
        JournalTransaction {
            sequence,
            blocks: blocks
                .iter()
                .map(|&(fs_block, journal_block)| LoggedBlock {
                    fs_block,
                    journal_block,
                    escaped: false,
                })
                .collect(),
            revoked: Vec::new(),
        }
    }

    #[test]
    fn copies_are_ordered_by_commit_and_found_by_journal_block() {
        let history = Ext4JournalHistory::new(
            1024,
            vec![
                transaction(7, &[(40, 2), (41, 3)]),
                transaction(8, &[(40, 5)]),
            ],
            vec![FsDataRun {
                logical_offset: 0,
                physical_offset: 1 << 20,
                length: 16 * 1024,
            }],
        );
        assert_eq!(
            history
                .copies(40)
                .iter()
                .map(|copy| (copy.order, copy.journal_block))
                .collect::<Vec<_>>(),
            [(1, 2), (2, 5)]
        );
        assert_eq!(
            history.copy_at(40, 1).map(|copy| copy.journal_block),
            Some(2)
        );
        assert_eq!(history.copy_at(40, 0), None);
        assert_eq!(history.copy_at(41, 1).map(|copy| copy.sequence), Some(7));
        assert_eq!(history.copy_at(42, 2), None);
        assert_eq!(
            history
                .copy_in_journal_block(5)
                .map(|(block, copy)| (block, copy.order)),
            Some((40, 2))
        );
        assert_eq!(
            journal_block_offset(history.journal_runs(), 1024, 3, 13 * 1024),
            Some((1 << 20) + 3 * 1024)
        );
        assert_eq!(
            journal_block_offset(history.journal_runs(), 1024, 3, 14 * 1024),
            None
        );
        assert_eq!(
            journal_block_offset(history.journal_runs(), 1024, 16, 1024),
            None
        );
        assert_eq!(history.journal().blocks.len(), 3);
    }
}
