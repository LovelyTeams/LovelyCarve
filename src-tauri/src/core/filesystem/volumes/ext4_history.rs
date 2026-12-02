//! Prior versions of ext4 metadata blocks kept in the jbd2 journal, indexed
//! by the filesystem block they belong to.
//!
//! [`Ext4JournalHistory`] is built once per volume from the committed
//! transactions of [`super::ext4_journal::scan`] and shared by every listing
//! of that volume (the evidence session caches it). It holds no block bytes:
//! a copy is read from the journal inode when a listing or a read needs it.

use std::collections::HashMap;

use crate::core::filesystem::tree::fs_tree::FsDataRun;
use crate::core::filesystem::volumes::ext4_journal::{Ext4Journal, JournalTransaction};

/// One copy of a filesystem block in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockCopy {
    /// Commit order of the transaction that logged the copy: the index of
    /// that transaction, oldest first. A higher order is newer.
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
    copies: HashMap<u64, Vec<BlockCopy>>,
    by_journal_block: HashMap<u32, (u64, BlockCopy)>,
    /// Where the journal inode's blocks are: journal-relative logical
    /// offsets mapped to backing offsets, ascending.
    journal_runs: Vec<FsDataRun>,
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
        let mut copies: HashMap<u64, Vec<BlockCopy>> = HashMap::new();
        let mut by_journal_block = HashMap::new();
        for (order, transaction) in transactions.iter().enumerate() {
            let order = u32::try_from(order).unwrap_or(u32::MAX);
            for block in &transaction.blocks {
                let copy = BlockCopy {
                    order,
                    sequence: transaction.sequence,
                    journal_block: block.journal_block,
                    escaped: block.escaped,
                };
                copies.entry(block.fs_block).or_default().push(copy);
                // A newer transaction owns the journal block it was written to.
                by_journal_block.insert(block.journal_block, (block.fs_block, copy));
            }
        }
        Self {
            block_size,
            transactions,
            copies,
            by_journal_block,
            journal_runs,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    /// Copies of filesystem block `fs_block`, oldest first.
    pub fn copies(&self, fs_block: u64) -> &[BlockCopy] {
        self.copies.get(&fs_block).map_or(&[], Vec::as_slice)
    }

    /// The newest copy of `fs_block` logged at or before commit `order`.
    pub fn copy_at(&self, fs_block: u64, order: u32) -> Option<BlockCopy> {
        self.copies(fs_block)
            .iter()
            .rev()
            .find(|copy| copy.order <= order)
            .copied()
    }

    /// The filesystem block and copy that journal block `journal_block`
    /// holds, if a committed transaction logged one there.
    pub fn copy_in_journal_block(&self, journal_block: u32) -> Option<(u64, BlockCopy)> {
        self.by_journal_block.get(&journal_block).copied()
    }

    /// Where the journal inode's blocks are.
    pub fn journal_runs(&self) -> &[FsDataRun] {
        &self.journal_runs
    }

    /// The block revisions and revoke records, as the journal view lists them.
    pub fn journal(&self) -> Ext4Journal {
        Ext4Journal::from_transactions(self.block_size, &self.transactions)
    }
}

/// Backing offset of journal block `journal_block` in the journal inode's
/// `runs` (ascending), or `None` for a block they do not map in full.
pub fn journal_block_offset(
    runs: &[FsDataRun],
    block_size: u32,
    journal_block: u32,
) -> Option<u64> {
    let logical = u64::from(journal_block) * u64::from(block_size);
    let index = runs
        .partition_point(|run| run.logical_offset <= logical)
        .checked_sub(1)?;
    let run = &runs[index];
    let within = logical - run.logical_offset;
    (within + u64::from(block_size) <= run.length).then(|| run.physical_offset + within)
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
            [(0, 2), (1, 5)]
        );
        assert_eq!(
            history.copy_at(40, 0).map(|copy| copy.journal_block),
            Some(2)
        );
        assert_eq!(history.copy_at(41, 0).map(|copy| copy.sequence), Some(7));
        assert_eq!(history.copy_at(42, 1), None);
        assert_eq!(
            history
                .copy_in_journal_block(5)
                .map(|(block, copy)| (block, copy.order)),
            Some((40, 1))
        );
        assert_eq!(
            journal_block_offset(history.journal_runs(), 1024, 3),
            Some((1 << 20) + 3 * 1024)
        );
        assert_eq!(journal_block_offset(history.journal_runs(), 1024, 16), None);
        assert_eq!(history.journal().blocks.len(), 3);
    }
}
