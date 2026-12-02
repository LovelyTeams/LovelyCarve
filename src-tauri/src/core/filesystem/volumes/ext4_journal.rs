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

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use crate::core::common::error::Failure;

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
        let transactions = scan(&layout, &mut |index, buffer| {
            let start = index as usize * block_size;
            let block = raw.get(start..start + block_size).ok_or_else(|| {
                anyhow::anyhow!(Failure::corrupt("jbd2 log block beyond the journal"))
            })?;
            buffer.copy_from_slice(block);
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

/// Reads journal block `index` (journal-relative) into the buffer.
pub type ReadJournalBlock<'r> = &'r mut dyn FnMut(u32, &mut [u8]) -> Result<()>;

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

/// Every committed transaction still in the log, oldest first.
///
/// One pass reads the log area once from `s_first`, hopping over the data
/// blocks a descriptor announces: a data block that began with the magic is
/// stored escaped, so only control blocks carry it. A transaction counts only
/// when its control blocks follow each other with one sequence and end in its
/// commit block. When a descriptor is not followed by a control block of its
/// own sequence, its transaction never completed and the blocks it announced
/// may hold older log content, so they are read too.
pub fn scan(
    layout: &JournalLayout,
    read_block: ReadJournalBlock<'_>,
) -> Result<Vec<JournalTransaction>> {
    let ring = layout.ring_len();
    let mut buffer = vec![0u8; layout.block_size as usize];
    let mut read = vec![false; ring as usize];
    let mut controls: HashMap<u32, Control> = HashMap::new();
    let mut load = |position: u32,
                    read: &mut Vec<bool>,
                    controls: &mut HashMap<u32, Control>|
     -> Result<Option<u64>> {
        let slot = (position - layout.first) as usize;
        if read[slot] {
            return Ok(controls.get(&position).map(Control::span));
        }
        read[slot] = true;
        read_block(position, &mut buffer)?;
        let control = parse_control(layout, &buffer);
        let span = control.as_ref().map(Control::span);
        if let Some(control) = control {
            controls.insert(position, control);
        }
        Ok(span)
    };

    let mut position = layout.first;
    let mut walked = 0u64;
    while walked < u64::from(ring) {
        let span = load(position, &mut read, &mut controls)?.unwrap_or(1);
        walked += span;
        position = layout.advance(position, span);
    }

    // A descriptor whose successor is not a control block of its sequence:
    // read the blocks it hopped over. Descriptors found there are checked
    // the same way in the next round.
    let mut checked = HashSet::new();
    loop {
        let pending: Vec<(u32, u64, u32)> = controls
            .iter()
            .filter(|(position, _)| !checked.contains(*position))
            .filter_map(|(&position, control)| match control {
                Control::Descriptor { sequence, .. } => Some((position, control.span(), *sequence)),
                Control::Revoke { .. } | Control::Commit { .. } => None,
            })
            .collect();
        if pending.is_empty() {
            break;
        }
        for (descriptor, span, sequence) in pending {
            checked.insert(descriptor);
            let next = layout.advance(descriptor, span);
            load(next, &mut read, &mut controls)?;
            let continues = controls
                .get(&next)
                .is_some_and(|following| following.sequence() == sequence);
            if !continues {
                for step in 1..span {
                    load(layout.advance(descriptor, step), &mut read, &mut controls)?;
                }
            }
        }
    }

    // Link each descriptor or revoke block to the control block right after
    // it in the same transaction, then walk back from every commit block.
    let mut previous: HashMap<u32, u32> = HashMap::new();
    for (&position, control) in &controls {
        if let Control::Descriptor { .. } | Control::Revoke { .. } = control {
            let next = layout.advance(position, control.span());
            if controls
                .get(&next)
                .is_some_and(|following| following.sequence() == control.sequence())
            {
                previous.insert(next, position);
            }
        }
    }
    let mut committed: Vec<(i64, u32, JournalTransaction)> = Vec::new();
    for (&commit, control) in &controls {
        let Control::Commit { sequence } = control else {
            continue;
        };
        let mut chain = Vec::new();
        let mut cursor = commit;
        while let Some(&before) = previous.get(&cursor) {
            if chain.len() > ring as usize {
                break;
            }
            chain.push(before);
            cursor = before;
        }
        chain.reverse();
        let mut transaction = JournalTransaction {
            sequence: *sequence,
            blocks: Vec::new(),
            revoked: Vec::new(),
        };
        for position in chain {
            match &controls[&position] {
                Control::Descriptor { tags, .. } => {
                    for (index, &(fs_block, escaped)) in tags.iter().enumerate() {
                        transaction.blocks.push(LoggedBlock {
                            fs_block,
                            journal_block: layout.advance(position, 1 + index as u64),
                            escaped,
                        });
                    }
                }
                Control::Revoke { blocks, .. } => transaction.revoked.extend_from_slice(blocks),
                Control::Commit { .. } => {}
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
