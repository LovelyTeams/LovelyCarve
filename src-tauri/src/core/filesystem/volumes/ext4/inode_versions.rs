//! The journal versions of inodes, collected in one pass over the journal's
//! copies of the inode tables.
//!
//! A table block holds the inodes of many files and is logged whenever one of
//! them changes: a busy one has thousands of copies. Every directory that names
//! an inode of such a block needs all of them, so a walk reads them once, in
//! log order and on several threads. Nearly every inode number in them still
//! belongs to the file it belonged to all along; only the others are kept.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Ext4Volume;
use crate::core::common::parallel::map_in_order;
use crate::core::evidence::image::DiskImage;
use crate::core::evidence::partitions::lvm2::layout::LinearLayout;
use crate::core::filesystem::volumes::ext4_history::{
    journal_block_offset, Ext4JournalHistory, FoundVersion, InodeVersions,
};
use crate::core::filesystem::volumes::ext4_journal::restore_escaped;
use crate::core::filesystem::volumes::ext4_raw::RawInode;
use crate::core::filesystem::volumes::ext4_recovery::{push_version, InodeState, InodeVersion};
use crate::core::filesystem::volumes::lvm::read_backing_into;

/// Most bytes of the journal read at once.
const WINDOW_BYTES: u64 = 2 * 1024 * 1024;
/// Other journal blocks between two table copies that are read with them.
const MAX_SKIPPED_BLOCKS: u32 = 16;

/// A block of an inode table that the journal logged.
#[derive(Debug)]
struct TableBlock {
    fs_block: u64,
    /// Where the block lies in the backing now; `None` outside the volume.
    live_offset: Option<u64>,
    /// The place of a block whose newest version only the journal holds.
    superseded_offset: Option<u64>,
    /// One of the copies has been written to that place.
    written_back: AtomicBool,
    first_inode: u32,
    inodes: u32,
    /// The copies in the journal, and the version in that place.
    copies: usize,
}

/// One of its copies.
#[derive(Debug, Clone, Copy)]
struct TableCopy {
    journal_block: u32,
    /// Where the copy lies in the backing.
    offset: u64,
    order: u32,
    escaped: bool,
    /// Index of its table block.
    table: usize,
}

/// The table blocks, and where and how they are read.
struct TableReader<'a> {
    image: &'a DiskImage,
    layout: Option<&'a LinearLayout>,
    block_size: usize,
    inode_size: usize,
    tables: Vec<TableBlock>,
}

impl Ext4Volume {
    /// The versions of the inode numbers that a deleted file may have had.
    /// `None` when a copy cannot be read, or only with synthesized bytes:
    /// listings then read the copies they need themselves and report what is
    /// wrong with those.
    pub(super) fn collect_inode_versions(
        &self,
        history: &Ext4JournalHistory,
    ) -> Option<InodeVersions> {
        let versions = self.read_inode_versions(history);
        if versions.is_none() {
            tracing::debug!(
                "journal copies of the inode tables of {} are read one by one",
                self.location.root_parent_id
            );
        }
        versions
    }

    fn read_inode_versions(&self, history: &Ext4JournalHistory) -> Option<InodeVersions> {
        let mut reader = TableReader {
            image: &self.image,
            layout: self.location.layout.as_ref(),
            block_size: usize::try_from(self.block_size).ok()?,
            inode_size: usize::from(self.fs.inode_size()),
            tables: Vec::new(),
        };
        let mut copies = self.table_copies(history, &mut reader.tables)?;
        copies.sort_unstable_by_key(|copy| copy.journal_block);
        let mut found = reader.versions_in(&windows(&copies, self.block_size))?;

        // What is in the place of a block is from before the log, unless it is
        // one of the copies.
        let earlier: Vec<TableCopy> = reader
            .tables
            .iter_mut()
            .enumerate()
            .filter_map(|(table, block)| {
                let offset = block.superseded_offset.take()?;
                (!*block.written_back.get_mut()).then_some(TableCopy {
                    journal_block: 0,
                    offset,
                    order: 0,
                    escaped: false,
                    table,
                })
            })
            .collect();
        found.extend(reader.versions_in(&earlier.chunks(1).collect::<Vec<_>>())?);
        let earlier_tables = earlier
            .iter()
            .map(|copy| reader.tables[copy.table].fs_block)
            .collect();
        Some(InodeVersions::new(found, earlier_tables))
    }

    /// The journal's copies of inode-table blocks, whose blocks go to `tables`.
    /// `None` for tables that overlap: a block would belong to several inode
    /// numbers.
    fn table_copies(
        &self,
        history: &Ext4JournalHistory,
        tables: &mut Vec<TableBlock>,
    ) -> Option<Vec<TableCopy>> {
        let inodes_per_block = self.block_size / u64::from(self.fs.inode_size());
        let inodes_per_group = u64::from(self.fs.inodes_per_group());
        let table_blocks = inodes_per_group.div_ceil(inodes_per_block);
        let mut groups: Vec<(u64, u64)> = self.fs.inode_tables().zip(0u64..).collect();
        groups.sort_unstable();
        if groups
            .windows(2)
            .any(|pair| pair[0].0.saturating_add(table_blocks) > pair[1].0)
        {
            return None;
        }
        let mut found = Vec::new();
        for (fs_block, copies) in history.copied_blocks() {
            let Some((first_block, group)) = groups
                .partition_point(|(first_block, _)| *first_block <= fs_block)
                .checked_sub(1)
                .map(|index| groups[index])
            else {
                continue;
            };
            // A damaged journal can name any block.
            if fs_block - first_block >= table_blocks {
                continue;
            }
            let within = (fs_block - first_block) * inodes_per_block;
            let Ok(first_inode) = u32::try_from(group * inodes_per_group + within + 1) else {
                continue;
            };
            let replayed = self.fs.layout().replayed_blocks(fs_block..fs_block + 1);
            let table = tables.len();
            tables.push(TableBlock {
                fs_block,
                live_offset: self
                    .block_offset(replayed.first().map_or(fs_block, |block| block.copy_index)),
                superseded_offset: replayed.first().and_then(|_| self.block_offset(fs_block)),
                written_back: AtomicBool::new(false),
                first_inode,
                inodes: inodes_per_block.min(inodes_per_group - within) as u32,
                copies: copies.len() + replayed.len(),
            });
            for copy in copies {
                found.push(TableCopy {
                    journal_block: copy.journal_block,
                    offset: journal_block_offset(
                        history.journal_runs(),
                        self.block_size as u32,
                        copy.journal_block,
                        self.block_size as usize,
                    )?,
                    order: copy.order,
                    escaped: copy.escaped,
                    table,
                });
            }
        }
        Some(found)
    }
}

/// Splits `copies`, in log order, into the ones to read together.
fn windows(copies: &[TableCopy], block_size: u64) -> Vec<&[TableCopy]> {
    let mut windows: Vec<Range<usize>> = Vec::new();
    for (index, copy) in copies.iter().enumerate() {
        let joined = windows.last_mut().filter(|window| {
            let (first, last) = (&copies[window.start], &copies[window.end - 1]);
            let blocks = copy.journal_block - last.journal_block;
            blocks <= MAX_SKIPPED_BLOCKS
                && copy.offset.checked_sub(last.offset) == Some(u64::from(blocks) * block_size)
                && copy.offset - first.offset + block_size <= WINDOW_BYTES
        });
        match joined {
            Some(window) => window.end = index + 1,
            None => windows.push(index..index + 1),
        }
    }
    windows.into_iter().map(|window| &copies[window]).collect()
}

impl TableReader<'_> {
    /// The [`Self::versions`] of each of `windows`, or `None` when the copies of
    /// one cannot be read, or only with synthesized bytes.
    fn versions_in(&self, windows: &[&[TableCopy]]) -> Option<Vec<FoundVersion>> {
        let failed = AtomicBool::new(false);
        let found = map_in_order(windows, Vec::new, |buffer, copies| {
            if failed.load(Ordering::Relaxed) {
                return None;
            }
            let (versions, faults) = self
                .image
                .collect_read_faults(|| self.versions(copies, buffer));
            let versions = versions.filter(|_| !faults.read_faults_detected);
            if versions.is_none() {
                failed.store(true, Ordering::Relaxed);
            }
            versions
        });
        let found: Option<Vec<Vec<FoundVersion>>> = found.into_iter().collect();
        found.map(|found| found.concat())
    }

    fn read(&self, offset: u64, buffer: &mut [u8]) -> Option<()> {
        let read = read_backing_into(self.image, self.layout, offset, buffer).ok()?;
        (read == buffer.len()).then_some(())
    }

    /// The versions that `copies`, which lie close to each other in log order,
    /// hold of inode numbers that a deleted file may have had. `None` when the
    /// copies cannot be read.
    fn versions(&self, copies: &[TableCopy], buffer: &mut Vec<u8>) -> Option<Vec<FoundVersion>> {
        let start = copies.first()?.offset;
        let length = usize::try_from(copies.last()?.offset - start).ok()? + self.block_size;
        // The table block as it is now goes behind the copies, and what is in
        // its place behind that.
        if buffer.len() < length + 2 * self.block_size {
            buffer.resize(length + 2 * self.block_size, 0);
        }
        let (logged, rest) = buffer.split_at_mut(length);
        let (live, rest) = rest.split_at_mut(self.block_size);
        let superseded = &mut rest[..self.block_size];
        self.read(start, logged)?;
        let place = |copy: &TableCopy| {
            let at = (copy.offset - start) as usize;
            at..at + self.block_size
        };
        for copy in copies.iter().filter(|copy| copy.escaped) {
            restore_escaped(&mut logged[place(copy)]);
        }

        let mut by_table = copies.to_vec();
        by_table.sort_unstable_by_key(|copy| (copy.table, copy.order));
        let mut found = Vec::new();
        let mut versions = Vec::new();
        for copies in by_table.chunk_by(|left, right| left.table == right.table) {
            let table = &self.tables[copies[0].table];
            let is_live = table
                .live_offset
                .is_some_and(|offset| self.read(offset, live).is_some());
            if let Some(offset) = table.superseded_offset {
                self.read(offset, superseded)?;
                if copies.iter().any(|copy| logged[place(copy)] == *superseded) {
                    table.written_back.store(true, Ordering::Relaxed);
                }
            }
            for slot in 0..table.inodes {
                let record = slot as usize * self.inode_size;
                let record = record..record + self.inode_size;
                versions.clear();
                let now = is_live
                    .then(|| inode_state(&live[record.clone()]))
                    .flatten();
                // Most copies of a table block differ in one inode.
                let mut previous: Option<(&[u8], Option<InodeState>)> = None;
                for copy in copies {
                    let bytes = &logged[place(copy)][record.clone()];
                    let state = match previous {
                        Some((same, state)) if same == bytes => state,
                        _ => inode_state(bytes),
                    };
                    previous = Some((bytes, state));
                    if let Some(state) = state {
                        let version = InodeVersion {
                            order: copy.order,
                            journal_block: copy.journal_block,
                            state,
                        };
                        push_version(&mut versions, 0, version);
                    }
                }
                let unchanged = |version: &InodeVersion| {
                    now.is_some_and(|now| now.linked && now.identity == version.state.identity)
                };
                // Versions elsewhere in the log may belong to another file.
                if copies.len() == table.copies && versions.iter().all(unchanged) {
                    continue;
                }
                found.extend(versions.iter().map(|version| FoundVersion {
                    inode: table.first_inode + slot,
                    unchanged: unchanged(version),
                    version: *version,
                }));
            }
        }
        Some(found)
    }
}

fn inode_state(bytes: &[u8]) -> Option<InodeState> {
    let inode = RawInode::parse(0, bytes).ok()?;
    Some(InodeState::of(&inode))
}
