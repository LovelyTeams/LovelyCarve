//! Deleted entries of a directory recovered from the jbd2 journal, and the
//! journal inode versions their node ids read.
//!
//! A recovered node id is `recover:<inode id>:<parent inode>:j<journal block>`
//! (`-<n>` follows when one version carries several names): the journal block
//! holds the inode-table copy the entry's size, times and content map come
//! from. Reads of such an id use that version, never the live inode, whose
//! number may belong to another file by now.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use super::{parse_ext4_id, Ext4Inode, Ext4Volume};
use crate::core::common::error::Failure;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, FsNode, NodeKind};
use crate::core::filesystem::volumes::ext4::{canonical_ext4_id, open_ext4_source, Ext4Source};
use crate::core::filesystem::volumes::ext4_history::{
    journal_block_offset, BlockCopy, Ext4JournalHistory,
};
use crate::core::filesystem::volumes::ext4_journal::{restore_escaped, scan, JournalLayout};
use crate::core::filesystem::volumes::ext4_raw::RawInode;
use crate::core::filesystem::volumes::ext4_recovery::{
    deleted_files, directory_records, incarnation, DirectoryRecord, Incarnation, InodeVersion,
    Sighting,
};
use crate::core::filesystem::volumes::lvm::read_backing_into;

/// The session-wide cell an ext volume's journal history is kept in.
pub type JournalHistoryCell = Arc<OnceLock<Arc<Ext4JournalHistory>>>;

/// Open the ext volume `source` of `session`, sharing the session's journal
/// history with every other open of that volume.
pub fn open_ext4_in_session(
    session: &Arc<EvidenceSession>,
    source: Ext4Source,
) -> anyhow::Result<Ext4Volume> {
    let mut volume = open_ext4_source(session, source)?;
    volume.journal_history = session.ext4_journal_history(source);
    Ok(volume)
}

/// The journal block of the inode version a journal-recovered node id reads
/// (`recover:ext4:…:j<block>`), or `None` for any other id.
pub fn journal_version_of(id: &str) -> Option<u32> {
    let rest = id.strip_prefix("recover:ext4:")?;
    let last = rest.rsplit(':').next()?.strip_prefix('j')?;
    last.split('-').next()?.parse().ok()
}

/// The directory being listed: its inode number, its live incarnation and
/// its journal versions.
struct DirectoryHistory {
    number: u64,
    identity: Incarnation,
    versions: Vec<InodeVersion>,
}

/// Journal block copies read while one directory is listed.
#[derive(Default)]
struct CopyCache(HashMap<u32, Vec<u8>>);

impl CopyCache {
    fn get(
        &mut self,
        volume: &Ext4Volume,
        history: &Ext4JournalHistory,
        copy: &BlockCopy,
    ) -> anyhow::Result<&[u8]> {
        Ok(match self.0.entry(copy.journal_block) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(slot) => slot.insert(volume.read_journal_copy(history, copy)?),
        })
    }
}

impl Ext4Volume {
    /// The journal's copies of this volume's blocks, read on first use. A
    /// journal that cannot be read leaves the history empty: listings then
    /// show what the live blocks hold.
    pub(crate) fn journal_history(&self) -> Arc<Ext4JournalHistory> {
        Arc::clone(
            self.journal_history
                .get_or_init(|| match self.read_journal_history() {
                    Ok(history) => Arc::new(history),
                    Err(error) => {
                        tracing::warn!(
                            "ext journal of {} is not used for recovery: {error:#}",
                            self.root_parent_id
                        );
                        Arc::new(Ext4JournalHistory::empty(self.block_size as u32))
                    }
                }),
        )
    }

    /// Scan the internal journal: every committed transaction still in it.
    /// A volume without an internal journal has an empty history.
    pub fn read_journal_history(&self) -> anyhow::Result<Ext4JournalHistory> {
        let block_size = u32::try_from(self.block_size)?;
        let Some(number) = self.journal_inode()? else {
            return Ok(Ext4JournalHistory::empty(block_size));
        };
        let inode = self.read_inode(number)?;
        let runs = self.data_runs(&inode)?;
        let mut superblock = vec![0u8; self.block_size as usize];
        self.read_journal_block(&runs, 0, &mut superblock)?;
        let layout = JournalLayout::parse(&superblock, inode.size / self.block_size)?;
        if layout.block_size != block_size {
            anyhow::bail!(Failure::corrupt(format!(
                "jbd2 block size {} differs from the filesystem's {block_size}",
                layout.block_size
            )));
        }
        let transactions = scan(&layout, &mut |index, buffer| {
            self.read_journal_block(&runs, index, buffer)
        })?;
        Ok(Ext4JournalHistory::new(block_size, transactions, runs))
    }

    /// Read journal block `index` of the journal inode at `runs`.
    fn read_journal_block(
        &self,
        runs: &[FsDataRun],
        index: u32,
        buffer: &mut [u8],
    ) -> anyhow::Result<()> {
        let offset =
            journal_block_offset(runs, self.block_size as u32, index).ok_or_else(|| {
                anyhow::anyhow!(Failure::corrupt(format!(
                    "journal block {index} is not mapped"
                )))
            })?;
        if read_backing_into(&self.image, self.layout.as_ref(), offset, buffer)? != buffer.len() {
            anyhow::bail!(Failure::corrupt(format!(
                "short read of journal block {index}"
            )));
        }
        Ok(())
    }

    /// The bytes of one journal copy, an escaped block's magic restored.
    pub(crate) fn read_journal_copy(
        &self,
        history: &Ext4JournalHistory,
        copy: &BlockCopy,
    ) -> anyhow::Result<Vec<u8>> {
        let mut block = vec![0u8; self.block_size as usize];
        self.read_journal_block(history.journal_runs(), copy.journal_block, &mut block)?;
        if copy.escaped {
            restore_escaped(&mut block);
        }
        Ok(block)
    }

    /// Where inode `number` is stored: its inode-table block and the byte
    /// offset of the record in that block.
    fn inode_location(&self, number: u64) -> anyhow::Result<(u64, usize)> {
        let (block, offset) = self
            .fs
            .inode_location(super::inode_number_to_u32(number)?)
            .map_err(|error| anyhow::anyhow!("inode {number} location: {error}"))?;
        Ok((block, usize::try_from(offset)?))
    }

    /// The inode record at `offset` of an inode-table copy, as a journal
    /// version of commit `order`.
    fn inode_from_copy(
        &self,
        number: u64,
        block: &[u8],
        offset: usize,
        order: u32,
    ) -> anyhow::Result<RawInode> {
        let size = usize::from(self.fs.inode_size());
        let bytes = block.get(offset..offset + size).ok_or_else(|| {
            anyhow::anyhow!(Failure::corrupt(format!(
                "inode {number} lies outside its table block"
            )))
        })?;
        let mut inode = RawInode::parse(number, bytes)?;
        inode.journal_order = Some(order);
        Ok(inode)
    }

    /// Every journal version of inode `number`, oldest first.
    fn inode_versions(
        &self,
        history: &Ext4JournalHistory,
        number: u64,
        cache: &mut CopyCache,
    ) -> anyhow::Result<Vec<InodeVersion>> {
        let (table_block, offset) = self.inode_location(number)?;
        let mut versions = Vec::new();
        for copy in history.copies(table_block) {
            let block = cache.get(self, history, copy)?;
            match self.inode_from_copy(number, block, offset, copy.order) {
                Ok(inode) => versions.push(InodeVersion {
                    order: copy.order,
                    journal_block: copy.journal_block,
                    inode,
                }),
                Err(error) => tracing::debug!(
                    "journal copy {} of inode {number} skipped: {error:#}",
                    copy.journal_block
                ),
            }
        }
        Ok(versions)
    }

    /// The inode a node id reads: the live inode, or for a journal-recovered
    /// id the version its journal block holds.
    pub fn node_inode(&self, id: &str) -> anyhow::Result<Ext4Inode> {
        let (_, number) = parse_ext4_id(&canonical_ext4_id(id))
            .ok_or_else(|| anyhow::anyhow!("ext4 id reparse failed: {id}"))?;
        let Some(journal_block) = journal_version_of(id) else {
            return self.read_inode(number);
        };
        let history = self.journal_history();
        let (table_block, offset) = self.inode_location(number)?;
        let copy = history
            .copy_in_journal_block(journal_block)
            .filter(|(fs_block, _)| *fs_block == table_block)
            .map(|(_, copy)| copy)
            .ok_or_else(|| {
                anyhow::anyhow!(Failure::not_found(format!(
                    "journal block {journal_block} holds no version of inode {number}"
                )))
            })?;
        let block = self.read_journal_copy(&history, &copy)?;
        self.inode_from_copy(number, &block, offset, copy.order)
    }

    /// `(logical block, filesystem block)` of every block of a directory.
    fn directory_blocks(&self, directory: &RawInode) -> anyhow::Result<Vec<(u64, u64)>> {
        let mut blocks = Vec::new();
        for run in self.data_runs(directory)? {
            let first_logical = run.logical_offset / self.block_size;
            let first_block = (run.physical_offset - self.base_offset) / self.block_size;
            for index in 0..run.length.div_ceil(self.block_size) {
                blocks.push((first_logical + index, first_block + index));
            }
        }
        Ok(blocks)
    }

    /// Whether a copy (of commit `order`) of the directory's block `fs_block`
    /// — logical block `logical` now — was part of this directory then. The
    /// first block names the directory in its `.` record; every block must
    /// also be mapped at that logical place by the directory's version of
    /// that commit, of the same incarnation as the live directory. A block
    /// reused from another directory, or one the directory grew into later,
    /// fails.
    fn copy_belongs(
        &self,
        directory: &DirectoryHistory,
        logical: u64,
        fs_block: u64,
        order: u32,
        records: &[DirectoryRecord],
    ) -> bool {
        let first = records.first();
        let names_itself =
            first.is_some_and(|record| record.name == "." && record.inode == directory.number);
        if (logical == 0 && !names_itself)
            || (logical != 0 && first.is_some_and(|record| record.name == "."))
        {
            return false;
        }
        match directory
            .versions
            .iter()
            .rev()
            .find(|version| version.order <= order)
        {
            Some(version) => {
                incarnation(&version.inode) == directory.identity
                    && version.inode.kind() == NodeKind::Dir
                    && self.maps_block(&version.inode, logical, fs_block)
            }
            None => logical == 0,
        }
    }

    fn maps_block(&self, directory: &RawInode, logical: u64, fs_block: u64) -> bool {
        match self.directory_blocks(directory) {
            Ok(blocks) => blocks.contains(&(logical, fs_block)),
            Err(error) => {
                tracing::debug!(
                    "journal version of directory {} has no usable map: {error:#}",
                    directory.number
                );
                false
            }
        }
    }

    /// Deleted entries of directory `number` (inode `directory`) that only
    /// the journal still names, as nodes of that directory.
    pub(super) fn journal_entries(
        &self,
        number: u64,
        directory: &RawInode,
    ) -> anyhow::Result<Vec<FsNode>> {
        let history = self.journal_history();
        if history.is_empty() || directory.is_inline_data() {
            return Ok(Vec::new());
        }
        // Most directories were not changed while the journal was written:
        // they cost a lookup per block, nothing is read.
        let blocks = self.directory_blocks(directory)?;
        if blocks
            .iter()
            .all(|(_, fs_block)| history.copies(*fs_block).is_empty())
        {
            return Ok(Vec::new());
        }
        let mut cache = CopyCache::default();
        let context = DirectoryHistory {
            number,
            identity: incarnation(directory),
            versions: self.inode_versions(&history, number, &mut cache)?,
        };
        let mut sightings: BTreeMap<u64, Vec<Sighting>> = BTreeMap::new();
        for (logical, fs_block) in blocks {
            for copy in history.copies(fs_block) {
                let Some(records) = directory_records(cache.get(self, &history, copy)?) else {
                    continue;
                };
                if !self.copy_belongs(&context, logical, fs_block, copy.order, &records) {
                    continue;
                }
                for record in records {
                    if record.name != "." && record.name != ".." {
                        sightings.entry(record.inode).or_default().push(Sighting {
                            order: copy.order,
                            name: record.name,
                            file_type: record.file_type,
                        });
                    }
                }
            }
        }

        let mut nodes = Vec::new();
        for (inode_number, sightings) in sightings {
            let versions = match self.inode_versions(&history, inode_number, &mut cache) {
                Ok(versions) => versions,
                Err(error) => {
                    tracing::debug!("journal entry for inode {inode_number} skipped: {error:#}");
                    continue;
                }
            };
            let live_inode = match self.read_inode(inode_number) {
                Ok(inode) => Some(inode),
                Err(error) => {
                    tracing::debug!("live inode {inode_number} unreadable: {error:#}");
                    None
                }
            };
            let mut names_per_version: HashMap<u32, usize> = HashMap::new();
            for file in deleted_files(&sightings, &versions, live_inode.as_ref()) {
                let journal_block = file.version.journal_block;
                let repeat = names_per_version.entry(journal_block).or_default();
                let suffix = match *repeat {
                    0 => String::new(),
                    count => format!("-{count}"),
                };
                *repeat += 1;
                let mut node = self.node_from_inode(
                    number,
                    inode_number,
                    &file.name,
                    file.file_type,
                    &file.version.inode,
                );
                node.id = format!(
                    "recover:{}:{number}:j{journal_block}{suffix}",
                    self.node_id(inode_number)
                );
                node.deleted = true;
                nodes.push(node);
            }
        }
        Ok(nodes)
    }
}

/// The inline content of a journal inode version: what `i_block` holds.
/// Inline data longer than `i_block` continues in an attribute of the inode
/// as it was then, which is not read.
pub(super) fn journal_inline_bytes(inode: &Ext4Inode) -> anyhow::Result<&[u8]> {
    let size = usize::try_from(inode.size)?;
    inode.block.get(..size).ok_or_else(|| {
        anyhow::anyhow!(Failure::unsupported(format!(
            "inline data of a journal version of inode {} beyond {} bytes",
            inode.number,
            inode.block.len()
        )))
    })
}
