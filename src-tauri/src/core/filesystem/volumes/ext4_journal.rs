//! ext4 jbd2 journal mining for forensic recovery.
//!
//! The jbd2 journal is a circular log of metadata (and, in `data=journal`
//! mode, data) blocks written ahead of their final location. ext4-view replays
//! it only to present the *latest committed* state; for forensics the journal
//! is the opposite — it holds *prior* versions of inode-table, directory, and
//! bitmap blocks that the live filesystem has since overwritten.
//! [`super::ext4_history`] indexes those copies and turns them back into
//! deleted directory entries and inode versions.
//!
//! ext4-view also decodes the structures of the journal. It replays the log
//! from `s_start` on, while this module reads all of it: every committed
//! transaction still in it, in commit order. A clean journal (`s_start` = 0)
//! still holds its last transactions, so the scan never depends on `s_start`.

use std::num::NonZeroU32;
use std::ops::Range;

use anyhow::Result;
use ext4_view::{JournalControlBlock as Control, JournalLayout};

use crate::core::common::error::Failure;
use crate::core::common::parallel::map_in_order;

/// One historical filesystem block captured in the journal.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct JournalBlockRef {
    /// Commit sequence (transaction id) this revision belongs to. Higher =
    /// more recent.
    pub sequence: u32,
    /// Target filesystem block number this journal entry will be written to.
    pub fs_block: u64,
    /// Offset (in bytes, journal-relative) of the data block in the journal
    /// inode's stream — read `block_size` bytes here for the historical
    /// content.
    pub journal_offset: u64,
}

/// Parsed jbd2 journal: the historical block revisions of every committed
/// transaction plus the revoked blocks.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Ext4Journal {
    pub block_size: u32,
    /// Number of committed transactions in the log.
    pub transactions: u32,
    /// Every captured block revision, oldest transaction first.
    pub blocks: Vec<JournalBlockRef>,
    /// Filesystem blocks marked revoked (their journalled copies are stale).
    pub revoked: Vec<u64>,
}

impl Ext4Journal {
    /// The block revisions of `transactions` (in commit order).
    pub fn from_transactions(block_size: u32, transactions: &[JournalTransaction]) -> Self {
        let mut journal = Self {
            block_size,
            transactions: u32::try_from(transactions.len()).unwrap_or(u32::MAX),
            ..Self::default()
        };
        for transaction in transactions {
            journal
                .blocks
                .extend(transaction.blocks.iter().map(|block| JournalBlockRef {
                    sequence: transaction.sequence,
                    fs_block: block.fs_block,
                    journal_offset: u64::from(block.journal_block) * u64::from(block_size),
                }));
            journal.revoked.extend_from_slice(&transaction.revoked);
        }
        journal
    }
}

/// One filesystem block a committed transaction logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoggedBlock {
    /// The filesystem block the copy belongs to.
    pub fs_block: u64,
    /// Journal-relative block holding the copy.
    pub journal_block: u32,
    /// The block began with the jbd2 magic, so its copy stores those four
    /// bytes zeroed (`JBD2_FLAG_ESCAPE`).
    pub escaped: bool,
}

/// A committed transaction: its blocks in log order and its revoke records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalTransaction {
    pub sequence: u32,
    pub blocks: Vec<LoggedBlock>,
    pub revoked: Vec<u64>,
}

/// Reads the journal superblock (journal block 0) of a journal inode that holds
/// `journal_blocks` blocks.
pub fn journal_layout(superblock: &[u8], journal_blocks: u64) -> Result<JournalLayout> {
    let journal_blocks = u32::try_from(journal_blocks).unwrap_or(u32::MAX);
    JournalLayout::from_superblock(superblock, journal_blocks)
        .map_err(|error| anyhow::anyhow!(Failure::corrupt(format!("ext journal: {error}"))))
}

/// Reads consecutive journal blocks, from `index` (journal-relative) on, into
/// the buffer. The scan reads several at once only to save time: when that fails
/// it reads the ones it needs by themselves.
pub type ReadJournalBlocks<'r> = &'r (dyn Fn(u32, &mut [u8]) -> Result<()> + Sync);

/// The first bytes of the log, which show what the rest is like.
const SAMPLE_BYTES: u64 = 4 * 1024 * 1024;
/// Average distance between control blocks up to which the whole log is read:
/// nothing worth mentioning could be left out between them.
const WHOLE_READ_DISTANCE: u64 = 64 * 1024;
/// Bytes of the log one thread reads at once.
const WINDOW_BYTES: u32 = 1024 * 1024;

/// What is known of a log block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LogBlock {
    Unread,
    Data,
    Control {
        /// Its place in [`Log::controls`].
        index: u32,
        /// The scan has come to it.
        reached: bool,
    },
}

/// The log area while it is scanned.
struct Log<'a> {
    layout: &'a JournalLayout,
    read_blocks: ReadJournalBlocks<'a>,
    blocks: Vec<LogBlock>,
    controls: Vec<Control>,
    /// The control blocks the scan has come to, in that order.
    reached: Vec<u32>,
    /// The block that is read by itself.
    buffer: Vec<u8>,
}

impl<'a> Log<'a> {
    fn new(layout: &'a JournalLayout, read_blocks: ReadJournalBlocks<'a>) -> Self {
        Self {
            layout,
            read_blocks,
            blocks: vec![LogBlock::Unread; layout.log_blocks().len()],
            controls: Vec::new(),
            reached: Vec::new(),
            buffer: vec![0; layout.block_size() as usize],
        }
    }

    fn slot(&self, position: u32) -> usize {
        (position - self.layout.log_blocks().start) as usize
    }

    fn add(&mut self, slot: usize, control: Option<Control>) {
        self.blocks[slot] = match control {
            Some(control) => {
                self.controls.push(control);
                LogBlock::Control {
                    index: self.controls.len() as u32 - 1,
                    reached: false,
                }
            }
            None => LogBlock::Data,
        };
    }

    /// Comes to the block at `position`: its control block, if it is one.
    fn reach(&mut self, position: u32) -> Result<Option<&Control>> {
        let slot = self.slot(position);
        if self.blocks[slot] == LogBlock::Unread {
            (self.read_blocks)(position, &mut self.buffer)?;
            self.add(slot, self.layout.control_block(&self.buffer));
        }
        let LogBlock::Control { index, reached } = &mut self.blocks[slot] else {
            return Ok(None);
        };
        if !std::mem::replace(reached, true) {
            self.reached.push(position);
        }
        Ok(Some(&self.controls[*index as usize]))
    }

    /// The control block at `position`, if the scan has come to one there.
    fn control(&self, position: u32) -> Option<&Control> {
        match self.blocks[self.slot(position)] {
            LogBlock::Control {
                index,
                reached: true,
            } => Some(&self.controls[index as usize]),
            LogBlock::Control { reached: false, .. } | LogBlock::Unread | LogBlock::Data => None,
        }
    }

    /// The control blocks the scan has come to, and where they are.
    fn reached(&self) -> impl Iterator<Item = (u32, &Control)> {
        self.reached
            .iter()
            .filter_map(|&position| Some((position, self.control(position)?)))
    }

    /// Reads the log from block `start` of the log area on, several threads at a
    /// time.
    fn read_ahead(&mut self, start: u32) {
        let block_size = self.layout.block_size() as usize;
        let window = (WINDOW_BYTES / self.layout.block_size()).max(1);
        let end = self.blocks.len() as u32;
        let windows: Vec<Range<u32>> = (start..end)
            .step_by(window as usize)
            .map(|first| first..end.min(first + window))
            .collect();
        let (layout, read_blocks) = (self.layout, self.read_blocks);
        let found = map_in_order(&windows, Vec::new, |buffer: &mut Vec<u8>, window| {
            buffer.resize(window.len() * block_size, 0);
            match read_blocks(layout.log_blocks().start + window.start, buffer) {
                Ok(()) => Some(
                    buffer
                        .chunks_exact(block_size)
                        .map(|block| layout.control_block(block))
                        .collect::<Vec<_>>(),
                ),
                Err(error) => {
                    tracing::debug!("journal blocks {window:?} are read one by one: {error:#}");
                    None
                }
            }
        });
        for (window, controls) in windows.into_iter().zip(found) {
            for (slot, control) in window.zip(controls.into_iter().flatten()) {
                self.add(slot as usize, control);
            }
        }
    }
}

/// Every committed transaction still in the log, oldest first.
///
/// One pass goes through the log area once from `s_first`, hopping over the data
/// blocks a descriptor announces: a data block that began with the magic is
/// stored escaped, so only control blocks carry it. A transaction counts only
/// when its control blocks follow each other with one sequence and end in its
/// commit block. When a descriptor is not followed by a control block of its
/// own sequence, its transaction never completed and the blocks it announced
/// may hold older log content, so they are looked at too.
pub fn scan(
    layout: &JournalLayout,
    read_blocks: ReadJournalBlocks<'_>,
) -> Result<Vec<JournalTransaction>> {
    let ring = layout.log_blocks().len();
    let mut log = Log::new(layout, read_blocks);
    let mut position = layout.log_blocks().start;
    let (mut walked, mut steps) = (0u64, 0u64);
    let mut sampled = false;
    while walked < ring as u64 {
        let bytes = walked * u64::from(layout.block_size());
        if !sampled && bytes >= SAMPLE_BYTES {
            sampled = true;
            if bytes <= steps * WHOLE_READ_DISTANCE {
                log.read_ahead(walked as u32);
            }
        }
        let span = log.reach(position)?.map_or(1, Control::span);
        walked += u64::from(span);
        steps += 1;
        position = layout.advance(position, span);
    }

    // A descriptor whose successor is not a control block of its sequence:
    // look at the blocks it hopped over. Descriptors found there are checked
    // the same way.
    let mut checked = 0;
    while let Some(&descriptor) = log.reached.get(checked) {
        checked += 1;
        let Some(control @ Control::Descriptor { sequence, .. }) = log.control(descriptor) else {
            continue;
        };
        let (span, sequence) = (control.span(), *sequence);
        let continues = log
            .reach(layout.advance(descriptor, span))?
            .is_some_and(|following| following.sequence() == sequence);
        if !continues {
            for step in 1..span {
                log.reach(layout.advance(descriptor, step))?;
            }
        }
    }

    // Link each descriptor or revoke block to the control block right after
    // it in the same transaction, then walk back from every commit block.
    let mut previous: Vec<Option<NonZeroU32>> = vec![None; ring];
    for (position, control) in log.reached() {
        if let Control::Descriptor { .. } | Control::Revocation { .. } = control {
            let next = layout.advance(position, control.span());
            if log
                .control(next)
                .is_some_and(|following| following.sequence() == control.sequence())
            {
                previous[log.slot(next)] = NonZeroU32::new(position);
            }
        }
    }
    let mut committed: Vec<(i64, u32, JournalTransaction)> = Vec::new();
    for (commit, control) in log.reached() {
        let Control::Commit { sequence } = control else {
            continue;
        };
        let mut chain = Vec::new();
        let mut cursor = commit;
        while let Some(before) = previous[log.slot(cursor)] {
            if chain.len() > ring {
                break;
            }
            cursor = before.get();
            chain.push(cursor);
        }
        let mut transaction = JournalTransaction {
            sequence: *sequence,
            blocks: Vec::new(),
            revoked: Vec::new(),
        };
        for position in chain.into_iter().rev() {
            match log.control(position) {
                Some(Control::Descriptor { tags, .. }) => {
                    for (step, tag) in (1..).zip(tags) {
                        transaction.blocks.push(LoggedBlock {
                            fs_block: tag.block_index,
                            journal_block: layout.advance(position, step),
                            escaped: tag.is_escaped,
                        });
                    }
                }
                Some(Control::Revocation { blocks, .. }) => {
                    transaction.revoked.extend_from_slice(blocks);
                }
                Some(Control::Commit { .. }) | None => {}
            }
        }
        // Transaction ids wrap; order them relative to the superblock's.
        let age = i64::from(sequence.wrapping_sub(layout.sequence()) as i32);
        committed.push((age, commit, transaction));
    }
    committed.sort_by_key(|(age, commit, _)| (*age, *commit));
    Ok(committed
        .into_iter()
        .map(|(_, _, transaction)| transaction)
        .collect())
}

/// Put back the four bytes jbd2 zeroed in the copy of a block that began
/// with its magic (a tag with `JBD2_FLAG_ESCAPE`).
pub(crate) fn restore_escaped(block: &mut [u8]) {
    if let Some(head) = block.get_mut(..4) {
        head.copy_from_slice(&JournalLayout::MAGIC);
    }
}

#[cfg(test)]
#[path = "ext4_journal_tests.rs"]
mod tests;
