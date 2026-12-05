// Copyright 2024 Google LLC
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

pub(crate) mod layout;
mod replay;

#[cfg(all(test, feature = "std"))]
mod tests;

use crate::Ext4;
use crate::block_index::FsBlockIndex;
use crate::error::Ext4Error;
use alloc::vec::Vec;
use core::ops::Range;

/// A block whose newest version only the journal holds.
///
/// Its place in the filesystem has an earlier version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReplayedBlock {
    /// Absolute index of the block.
    pub block_index: u64,

    /// Absolute index of the journal block with its data.
    pub copy_index: u64,

    /// Whether the block starts with the bytes that mark control blocks of
    /// the journal. The journal has zeroes in their place.
    pub is_escaped: bool,
}

#[derive(Debug)]
pub(crate) struct Journal {
    /// The blocks to look up in the journal, in ascending order.
    blocks: Vec<ReplayedBlock>,

    /// Why the log was not replayed, or not all of it.
    problem: Option<Ext4Error>,
}

impl Journal {
    /// Create an empty journal.
    pub(crate) fn empty() -> Self {
        Self {
            blocks: Vec::new(),
            problem: None,
        }
    }

    /// Load the journal of a filesystem that was not unmounted.
    ///
    /// If the filesystem was unmounted or has no journal, an empty journal is
    /// returned. The same goes for a journal that can't be replayed: the
    /// filesystem is then read as its blocks are.
    ///
    /// # Errors
    ///
    /// An error is returned only if the journal could not be read.
    pub(crate) fn load(fs: &Ext4) -> Result<Self, Ext4Error> {
        let Some(journal_inode) = fs.0.superblock.journal_inode else {
            return Ok(Self::empty());
        };
        match replay::replay(fs, journal_inode) {
            Err(err) if !matches!(err, Ext4Error::Io(_)) => Ok(Self {
                blocks: Vec::new(),
                problem: Some(err),
            }),
            journal => journal,
        }
    }

    /// Whether the journal holds nothing that the filesystem doesn't.
    pub(crate) fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Get the blocks of `range` that have to be read from the journal.
    pub(crate) fn blocks(&self, range: Range<FsBlockIndex>) -> &[ReplayedBlock] {
        let position = |block_index| {
            self.blocks
                .partition_point(|block| block.block_index < block_index)
        };
        let start = position(range.start);
        &self.blocks[start..position(range.end).max(start)]
    }

    /// Get the block `block_index`, if it has to be read from the journal.
    pub(crate) fn block(&self, block_index: FsBlockIndex) -> Option<&ReplayedBlock> {
        let index = self
            .blocks
            .binary_search_by_key(&block_index, |block| block.block_index)
            .ok()?;
        Some(&self.blocks[index])
    }

    pub(crate) fn problem(&self) -> Option<&Ext4Error> {
        self.problem.as_ref()
    }
}
