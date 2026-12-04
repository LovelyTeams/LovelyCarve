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
//! The vendored crate's jbd2 reader replays only checksummed 64-bit journals
//! from `s_start`, so this module decodes the jbd2 structures (big-endian,
//! stable on-disk format) itself and reads the whole log: every committed
//! transaction still in it, in commit order. A clean journal (`s_start` = 0)
//! still holds its last transactions, so the scan never depends on `s_start`.

use std::num::NonZeroU32;
use std::ops::Range;

use anyhow::Result;

use crate::core::common::error::Failure;
use crate::core::common::parallel::map_in_order;

/// jbd2 block-header magic (`JBD2_MAGIC_NUMBER`), big-endian on disk.
const JBD2_MAGIC: u32 = 0xC03B_3998;

// jbd2 block types (`h_blocktype`).
const BLOCK_DESCRIPTOR: u32 = 1;
const BLOCK_COMMIT: u32 = 2;
const BLOCK_SUPERBLOCK_V1: u32 = 3;
const BLOCK_SUPERBLOCK_V2: u32 = 4;
const BLOCK_REVOKE: u32 = 5;

// `s_feature_incompat` bits (`JBD2_FEATURE_INCOMPAT_*`).
const FEATURE_64BIT: u32 = 0x2;
const FEATURE_CSUM_V2: u32 = 0x8;
const FEATURE_CSUM_V3: u32 = 0x10;
const FEATURE_FAST_COMMIT: u32 = 0x20;

/// Fast-commit blocks at the end of the journal when the superblock leaves
/// `s_num_fc_blks` at 0 (`JBD2_DEFAULT_FAST_COMMIT_BLOCKS`).
const DEFAULT_FAST_COMMIT_BLOCKS: u32 = 256;

// Descriptor tag flags (`JBD2_FLAG_*`), the low 16 bits of `t_flags`.
const TAG_ESCAPED: u16 = 0x1;
const TAG_SAME_UUID: u16 = 0x2;
const TAG_LAST: u16 = 0x8;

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

    /// Parses an in-memory jbd2 journal image (journal-inode logical bytes).
    pub fn parse_bytes(raw: &[u8]) -> Result<Self> {
        let header = raw
            .get(..1024)
            .ok_or_else(|| anyhow::anyhow!(Failure::corrupt("jbd2 journal too small")))?;
        let block_size = be32(header, 12).unwrap_or(0) as usize;
        let superblock = raw.get(..block_size).ok_or_else(|| {
            anyhow::anyhow!(Failure::corrupt(format!(
                "jbd2 superblock block size invalid: {block_size}"
            )))
        })?;
        let layout = JournalLayout::parse(superblock, (raw.len() / block_size.max(1)) as u64)?;
        let transactions = scan(&layout, &|index, buffer| {
            let start = index as usize * block_size;
            let blocks = raw.get(start..start + buffer.len()).ok_or_else(|| {
                anyhow::anyhow!(Failure::corrupt("jbd2 log block beyond the journal"))
            })?;
            buffer.copy_from_slice(blocks);
            Ok(())
        })?;
        Ok(Self::from_transactions(layout.block_size, &transactions))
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

/// The log area and record formats a journal superblock describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalLayout {
    pub block_size: u32,
    /// First log block (`s_first`).
    pub first: u32,
    /// One past the last log block: `s_maxlen` less the fast-commit area.
    pub end: u32,
    /// `s_sequence`: the first transaction to replay, or the next one to
    /// write when the journal is clean.
    pub sequence: u32,
    pub incompat: u32,
}

impl JournalLayout {
    /// Reads the journal superblock (journal block 0, `block_size` bytes) of
    /// a journal inode holding `journal_blocks` blocks.
    pub fn parse(block: &[u8], journal_blocks: u64) -> Result<Self> {
        if be32(block, 0) != Some(JBD2_MAGIC) {
            anyhow::bail!(Failure::corrupt("not a jbd2 journal (bad magic)"));
        }
        let incompat = match be32(block, 4) {
            Some(BLOCK_SUPERBLOCK_V1) => 0,
            Some(BLOCK_SUPERBLOCK_V2) => be32(block, 0x28).unwrap_or(0),
            other => anyhow::bail!(Failure::corrupt(format!(
                "jbd2 block 0 is not a superblock (type {})",
                other.unwrap_or(0)
            ))),
        };
        let block_size = be32(block, 0x0c).unwrap_or(0);
        if block_size < 1024 || !block_size.is_power_of_two() || block_size as usize != block.len()
        {
            anyhow::bail!(Failure::corrupt(format!(
                "jbd2 superblock block size invalid: {block_size}"
            )));
        }
        let held = u32::try_from(journal_blocks).unwrap_or(u32::MAX);
        let maxlen = match be32(block, 0x10).unwrap_or(0) {
            0 => held,
            maxlen => maxlen.min(held),
        };
        let fast_commit = if incompat & FEATURE_FAST_COMMIT != 0 {
            match be32(block, 0x54).unwrap_or(0) {
                0 => DEFAULT_FAST_COMMIT_BLOCKS,
                blocks => blocks,
            }
        } else {
            0
        };
        let first = be32(block, 0x14).unwrap_or(0);
        let end = maxlen.saturating_sub(fast_commit);
        if first == 0 || first >= end {
            anyhow::bail!(Failure::corrupt(format!(
                "jbd2 log area is empty: first {first}, end {end}"
            )));
        }
        Ok(Self {
            block_size,
            first,
            end,
            sequence: be32(block, 0x18).unwrap_or(0),
            incompat,
        })
    }

    /// Bytes of one descriptor tag (`journal_tag_bytes`).
    fn tag_bytes(&self) -> usize {
        if self.incompat & FEATURE_CSUM_V3 != 0 {
            return 16;
        }
        // `journal_block_tag_t`: blocknr, checksum16, flags, blocknr_high.
        let mut size = 12;
        if self.incompat & FEATURE_CSUM_V2 != 0 {
            size += 2;
        }
        if self.incompat & FEATURE_64BIT == 0 {
            size -= 4;
        }
        size
    }

    /// Bytes of the checksum tail of descriptor and revoke blocks.
    fn tail_bytes(&self) -> usize {
        if self.incompat & (FEATURE_CSUM_V2 | FEATURE_CSUM_V3) != 0 {
            4
        } else {
            0
        }
    }

    fn has_64bit_blocks(&self) -> bool {
        self.incompat & FEATURE_64BIT != 0
    }

    fn ring_len(&self) -> u32 {
        self.end - self.first
    }

    /// The log block `steps` after `position`, wrapping at the end of the
    /// log area.
    fn advance(&self, position: u32, steps: u64) -> u32 {
        let ring = u64::from(self.ring_len());
        let offset = (u64::from(position - self.first) + steps) % ring;
        self.first + offset as u32
    }

    fn descriptor_tags(&self, block: &[u8]) -> Vec<(u64, bool)> {
        let tag_bytes = self.tag_bytes();
        let limit = block.len().saturating_sub(self.tail_bytes());
        let mut offset = 12;
        let mut tags = Vec::new();
        while offset + tag_bytes <= limit {
            let tag = &block[offset..offset + tag_bytes];
            let low = be32(tag, 0).unwrap_or(0);
            let flags = u16::from_be_bytes([tag[6], tag[7]]);
            let high = if self.has_64bit_blocks() {
                be32(tag, 8).unwrap_or(0)
            } else {
                0
            };
            tags.push((
                (u64::from(high) << 32) | u64::from(low),
                flags & TAG_ESCAPED != 0,
            ));
            offset += tag_bytes;
            if flags & TAG_SAME_UUID == 0 {
                offset += 16;
            }
            if flags & TAG_LAST != 0 {
                break;
            }
        }
        tags
    }

    fn revoked_blocks(&self, block: &[u8]) -> Vec<u64> {
        // `r_count` counts the bytes in use, the 16-byte header included.
        let used = (be32(block, 12).unwrap_or(0) as usize)
            .min(block.len().saturating_sub(self.tail_bytes()));
        let record = if self.has_64bit_blocks() { 8 } else { 4 };
        let mut offset = 16;
        let mut blocks = Vec::new();
        while offset + record <= used {
            blocks.push(if record == 8 {
                (u64::from(be32(block, offset).unwrap_or(0)) << 32)
                    | u64::from(be32(block, offset + 4).unwrap_or(0))
            } else {
                u64::from(be32(block, offset).unwrap_or(0))
            });
            offset += record;
        }
        blocks
    }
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

/// A jbd2 control block found in the log.
#[derive(Debug, Clone)]
enum Control {
    Descriptor {
        sequence: u32,
        tags: Vec<(u64, bool)>,
    },
    Revoke {
        sequence: u32,
        blocks: Vec<u64>,
    },
    Commit {
        sequence: u32,
    },
}

impl Control {
    fn sequence(&self) -> u32 {
        match self {
            Self::Descriptor { sequence, .. }
            | Self::Revoke { sequence, .. }
            | Self::Commit { sequence } => *sequence,
        }
    }

    /// Log blocks this control block and the data it describes take.
    fn span(&self) -> u64 {
        match self {
            Self::Descriptor { tags, .. } => 1 + tags.len() as u64,
            Self::Revoke { .. } | Self::Commit { .. } => 1,
        }
    }
}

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
            blocks: vec![LogBlock::Unread; layout.ring_len() as usize],
            controls: Vec::new(),
            reached: Vec::new(),
            buffer: vec![0; layout.block_size as usize],
        }
    }

    fn slot(&self, position: u32) -> usize {
        (position - self.layout.first) as usize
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
            self.add(slot, parse_control(self.layout, &self.buffer));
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
        let block_size = self.layout.block_size as usize;
        let window = (WINDOW_BYTES / self.layout.block_size).max(1);
        let end = self.layout.ring_len();
        let windows: Vec<Range<u32>> = (start..end)
            .step_by(window as usize)
            .map(|first| first..end.min(first + window))
            .collect();
        let (layout, read_blocks) = (self.layout, self.read_blocks);
        let found = map_in_order(&windows, Vec::new, |buffer: &mut Vec<u8>, window| {
            buffer.resize(window.len() * block_size, 0);
            match read_blocks(layout.first + window.start, buffer) {
                Ok(()) => Some(
                    buffer
                        .chunks_exact(block_size)
                        .map(|block| parse_control(layout, block))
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
    let ring = layout.ring_len();
    let mut log = Log::new(layout, read_blocks);
    let mut position = layout.first;
    let (mut walked, mut steps) = (0u64, 0u64);
    let mut sampled = false;
    while walked < u64::from(ring) {
        let bytes = walked * u64::from(layout.block_size);
        if !sampled && bytes >= SAMPLE_BYTES {
            sampled = true;
            if bytes <= steps * WHOLE_READ_DISTANCE {
                log.read_ahead(walked as u32);
            }
        }
        let span = log.reach(position)?.map_or(1, Control::span);
        walked += span;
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
    let mut previous: Vec<Option<NonZeroU32>> = vec![None; ring as usize];
    for (position, control) in log.reached() {
        if let Control::Descriptor { .. } | Control::Revoke { .. } = control {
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
            if chain.len() > ring as usize {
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
                    for (index, &(fs_block, escaped)) in tags.iter().enumerate() {
                        transaction.blocks.push(LoggedBlock {
                            fs_block,
                            journal_block: layout.advance(position, 1 + index as u64),
                            escaped,
                        });
                    }
                }
                Some(Control::Revoke { blocks, .. }) => {
                    transaction.revoked.extend_from_slice(blocks);
                }
                Some(Control::Commit { .. }) | None => {}
            }
        }
        // Transaction ids wrap; order them relative to the superblock's.
        let age = i64::from(sequence.wrapping_sub(layout.sequence) as i32);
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
        head.copy_from_slice(&JBD2_MAGIC.to_be_bytes());
    }
}

fn parse_control(layout: &JournalLayout, block: &[u8]) -> Option<Control> {
    if be32(block, 0) != Some(JBD2_MAGIC) {
        return None;
    }
    let sequence = be32(block, 8)?;
    match be32(block, 4)? {
        BLOCK_DESCRIPTOR => Some(Control::Descriptor {
            sequence,
            tags: layout.descriptor_tags(block),
        }),
        BLOCK_REVOKE => Some(Control::Revoke {
            sequence,
            blocks: layout.revoked_blocks(block),
        }),
        BLOCK_COMMIT => Some(Control::Commit { sequence }),
        // Superblock copies and unknown block types end nothing.
        _ => None,
    }
}

fn be32(buf: &[u8], off: usize) -> Option<u32> {
    buf.get(off..off + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[cfg(test)]
#[path = "ext4_journal_tests.rs"]
mod tests;
