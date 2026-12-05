//! Deleted entries of a directory recovered from the jbd2 journal, and the
//! journal inode versions their node ids read. A removed directory that the
//! journal recovered lists its entries the same way, from the versions of the
//! blocks its own version maps.
//!
//! A recovered node id is `recover:<inode id>:<parent inode>:j<journal block>`
//! (`-<n>` follows when one version carries several names): the journal block
//! holds the inode-table copy the entry's size, times and content map come
//! from. `j0` is the version in the inode table itself, which is out of date on a
//! volume that was not unmounted. Reads of such an id use that version, never the
//! live inode, whose number may belong to another file by now.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use super::{inode_number_to_u32, parse_ext4_id, Ext4Inode, Ext4Volume};
use crate::core::common::error::Failure;
use crate::core::evidence::image::DiskImage;
use crate::core::evidence::partitions::lvm2::layout::LinearLayout;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, FsNode, NodeKind};
use crate::core::filesystem::volumes::ext4::canonical_ext4_id;
use crate::core::filesystem::volumes::ext4_history::{
    journal_block_offset, BlockCopy, Ext4JournalHistory,
};
use crate::core::filesystem::volumes::ext4_journal::{journal_layout, restore_escaped, scan};
use crate::core::filesystem::volumes::ext4_raw::RawInode;
use crate::core::filesystem::volumes::ext4_recovery::{
    deleted_files, directory_records, incarnation, may_be_deleted, push_version, DirectoryRecord,
    Incarnation, InodeState, InodeVersion, Sighting,
};
use crate::core::filesystem::volumes::lvm::{read_backing_into, read_backing_into_direct};

/// The session-wide cell an ext volume's journal history is kept in.
pub type JournalHistoryCell = Arc<OnceLock<Arc<Ext4JournalHistory>>>;

/// The journal block of the inode version a journal-recovered node id reads
/// (`recover:ext4:…:j<block>`), or `None` for any other id.
pub fn journal_version_of(id: &str) -> Option<u32> {
    let rest = id.strip_prefix("recover:ext4:")?;
    let last = rest.rsplit(':').next()?.strip_prefix('j')?;
    last.split('-').next()?.parse().ok()
}

/// What the places of a directory's blocks hold, besides the journal's copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InPlace {
    /// The entries of the live directory. Only an earlier version that the
    /// replay put aside is history.
    Live,
    /// One more version of a removed directory's block, from before the log
    /// unless one of the copies is the same. The blocks of a removed directory
    /// are revoked, so where the power failed before the removal reached them,
    /// their places still name what the directory held.
    Removed,
}

/// The journal inode's blocks, for any thread to read.
struct JournalBlocks<'a> {
    image: &'a DiskImage,
    layout: Option<&'a LinearLayout>,
    runs: &'a [FsDataRun],
    block_size: usize,
}

impl JournalBlocks<'_> {
    /// Where `length` bytes from block `index` on lie.
    fn offset(&self, index: u32, length: usize) -> anyhow::Result<u64> {
        journal_block_offset(self.runs, self.block_size as u32, index, length).ok_or_else(|| {
            anyhow::anyhow!(Failure::corrupt(format!(
                "journal block {index} is not mapped"
            )))
        })
    }

    /// Reads consecutive blocks, from `index` on.
    fn read(&self, index: u32, buffer: &mut [u8]) -> anyhow::Result<()> {
        let offset = self.offset(index, buffer.len())?;
        let read = read_backing_into(self.image, self.layout, offset, buffer)?;
        ensure_whole_block(index, read, buffer)
    }

    /// Reads for the journal scan, which may read more than it needs. The
    /// operation that wants the history answers for the blocks the scan comes
    /// to, and only for those.
    fn read_for_scan(&self, index: u32, buffer: &mut [u8]) -> anyhow::Result<()> {
        if buffer.len() == self.block_size {
            return self.read(index, buffer);
        }
        let (read, faults) = self.image.collect_read_faults(|| self.read(index, buffer));
        anyhow::ensure!(
            !faults.read_faults_detected,
            "journal blocks from {index} on have unreadable sectors"
        );
        read
    }
}

/// Versions of inode-table blocks read while one directory is listed.
#[derive(Default)]
struct TableCopies {
    /// The journal's copies by journal block.
    copies: HashMap<u32, Vec<u8>>,
    /// What is in the place of a table block, if that is from before the log.
    earlier: HashMap<u64, Option<Vec<u8>>>,
}

impl TableCopies {
    fn get(
        &mut self,
        volume: &Ext4Volume,
        history: &Ext4JournalHistory,
        copy: &BlockCopy,
    ) -> anyhow::Result<&[u8]> {
        Ok(match self.copies.entry(copy.journal_block) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(slot) => {
                let started = Instant::now();
                let block = volume.read_journal_copy(history, copy)?;
                history.add_single_read(started.elapsed());
                slot.insert(block)
            }
        })
    }

    /// The version of inode-table block `table_block` from before the log: what
    /// is in its place, if the newest version is only in the journal and none of
    /// the versions there has been written back.
    fn earlier(
        &mut self,
        volume: &Ext4Volume,
        history: &Ext4JournalHistory,
        table_block: u64,
    ) -> anyhow::Result<Option<&[u8]>> {
        if !self.earlier.contains_key(&table_block) {
            let mut earlier = volume.superseded_block(table_block)?;
            if earlier.is_some() {
                match history.collected(|| volume.collect_inode_versions(history)) {
                    Some(collected) => {
                        earlier = earlier.filter(|_| collected.has_earlier(table_block))
                    }
                    None => {
                        for copy in history.copies(table_block) {
                            let block = self.get(volume, history, copy)?;
                            earlier = earlier.filter(|earlier| earlier != block);
                        }
                    }
                }
            }
            self.earlier.insert(table_block, earlier);
        }
        Ok(self.earlier.get(&table_block).and_then(Option::as_deref))
    }
}

/// A search for deleted files among the names that the journal's copies of one
/// directory hold.
struct DeletedSearch<'a> {
    volume: &'a Ext4Volume,
    history: &'a Ext4JournalHistory,
    /// The directory's inode number and the file that has it now.
    number: u64,
    identity: Incarnation,
    tables: TableCopies,
    /// The inode numbers met so far, and whether a deleted file may have had
    /// them. Nearly all names belong to files that are still there.
    candidates: HashMap<u32, bool>,
    /// Blocks of the directory's versions, by the journal block of the version.
    /// None where the number did not belong to this directory.
    versions: HashMap<u32, Vec<(u64, u64)>>,
    sightings: BTreeMap<u32, Vec<Sighting>>,
}

impl DeletedSearch<'_> {
    fn is_candidate(&mut self, inode: u32) -> bool {
        if let Some(&known) = self.candidates.get(&inode) {
            return known;
        }
        let versions = self
            .volume
            .deleted_versions(self.history, inode, &mut self.tables);
        let candidate = match versions {
            Ok(versions) => !versions.is_empty(),
            Err(error) => {
                tracing::debug!("journal entry for inode {inode} skipped: {error:#}");
                false
            }
        };
        self.candidates.insert(inode, candidate);
        candidate
    }

    /// Takes the names of candidates from `block`, the version of commit `order`
    /// of the directory's block `fs_block` — logical block `logical` now.
    fn add_copy(
        &mut self,
        (logical, fs_block): (u64, u64),
        order: u32,
        block: &[u8],
    ) -> anyhow::Result<()> {
        let Some(mut records) = directory_records(block) else {
            return Ok(());
        };
        let first = records.first().copied();
        records.retain(|record| !record.is_dot() && self.is_candidate(record.inode));
        if records.is_empty() || !self.belongs((logical, fs_block), order, first)? {
            return Ok(());
        }
        for record in records {
            self.sightings
                .entry(record.inode)
                .or_default()
                .push(Sighting {
                    order,
                    name: String::from_utf8_lossy(record.name).into_owned(),
                    file_type: record.file_type,
                });
        }
        Ok(())
    }

    /// Whether a copy (of commit `order`) of the directory's block `fs_block`
    /// — logical block `logical` now — was part of this directory then. The
    /// first block names the directory in its `.` record; every block must
    /// also be mapped at that logical place by the directory's version of
    /// that commit, of the same incarnation as the live directory. A block
    /// reused from another directory, or one the directory grew into later,
    /// fails.
    fn belongs(
        &mut self,
        (logical, fs_block): (u64, u64),
        order: u32,
        first: Option<DirectoryRecord<'_>>,
    ) -> anyhow::Result<bool> {
        let dot = first.filter(|record| record.name == b".");
        let names_itself = dot.is_some_and(|record| u64::from(record.inode) == self.number);
        if (logical == 0 && !names_itself) || (logical != 0 && dot.is_some()) {
            return Ok(false);
        }
        let (table_block, offset) = self.volume.inode_location(self.number)?;
        for copy in self.history.copies_until(table_block, order).iter().rev() {
            if !self.versions.contains_key(&copy.journal_block) {
                let block = self.tables.get(self.volume, self.history, copy)?;
                let version = self
                    .volume
                    .inode_from_copy(self.number, block, offset, copy.order);
                self.add_version(copy.journal_block, version);
            }
            if let Some(version) = self.versions.get(&copy.journal_block) {
                return Ok(version.contains(&(logical, fs_block)));
            }
        }
        // No commit until then changed the directory's inode.
        if !self.versions.contains_key(&0) {
            let earlier = self
                .tables
                .earlier(self.volume, self.history, table_block)?;
            if let Some(block) = earlier {
                let version = self.volume.inode_from_copy(self.number, block, offset, 0);
                self.add_version(0, version);
            }
        }
        Ok(match self.versions.get(&0) {
            Some(version) => version.contains(&(logical, fs_block)),
            None => logical == 0,
        })
    }

    /// Keeps the blocks of a version of the directory's inode.
    fn add_version(&mut self, journal_block: u32, version: anyhow::Result<RawInode>) {
        match version {
            Ok(version) => {
                let is_directory =
                    incarnation(&version) == self.identity && version.kind() == NodeKind::Dir;
                let blocks = if is_directory {
                    self.volume.version_blocks(&version)
                } else {
                    Vec::new()
                };
                self.versions.insert(journal_block, blocks);
            }
            Err(error) => tracing::debug!(
                "journal copy {journal_block} of inode {} skipped: {error:#}",
                self.number
            ),
        }
    }

    /// The deleted files, as nodes of the directory.
    fn into_nodes(mut self) -> Vec<FsNode> {
        let mut nodes = Vec::new();
        for (inode, sightings) in std::mem::take(&mut self.sightings) {
            let versions = self
                .volume
                .deleted_versions(self.history, inode, &mut self.tables);
            let versions = match versions {
                Ok(versions) => versions,
                Err(error) => {
                    tracing::debug!("journal entry for inode {inode} skipped: {error:#}");
                    continue;
                }
            };
            let mut names_per_version: HashMap<u32, usize> = HashMap::new();
            for file in deleted_files(&sightings, &versions, self.volume.live_state(inode)) {
                let journal_block = file.version.journal_block;
                let version = match self.volume.journal_inode_version(
                    self.history,
                    u64::from(inode),
                    journal_block,
                    &mut self.tables,
                ) {
                    Ok(version) => version,
                    Err(error) => {
                        tracing::debug!("journal entry for inode {inode} skipped: {error:#}");
                        continue;
                    }
                };
                let repeat = names_per_version.entry(journal_block).or_default();
                let suffix = match *repeat {
                    0 => String::new(),
                    count => format!("-{count}"),
                };
                *repeat += 1;
                let mut node = self.volume.node_from_inode(
                    self.number,
                    u64::from(inode),
                    &file.name,
                    file.file_type,
                    &version,
                );
                node.id = format!(
                    "recover:{}:{}:j{journal_block}{suffix}",
                    self.volume.node_id(u64::from(inode)),
                    self.number
                );
                node.deleted = true;
                nodes.push(node);
            }
        }
        nodes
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
                            self.location.root_parent_id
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
        let runs = self.runs_in_place(&inode)?;
        let journal = self.journal_blocks(&runs);
        let mut superblock = vec![0; journal.block_size];
        journal.read(0, &mut superblock)?;
        let layout = journal_layout(&superblock, inode.size / self.block_size)?;
        let transactions = scan(&layout, &|index, buffer| {
            journal.read_for_scan(index, buffer)
        })?;
        Ok(Ext4JournalHistory::new(block_size, transactions, runs))
    }

    /// The blocks of the journal inode at `runs`.
    fn journal_blocks<'a>(&'a self, runs: &'a [FsDataRun]) -> JournalBlocks<'a> {
        JournalBlocks {
            image: &self.image,
            layout: self.location.layout.as_ref(),
            runs,
            block_size: self.block_size as usize,
        }
    }

    /// Read one journal copy into `block`, an escaped block's magic restored.
    /// The copies of one block are scattered over the journal, so what lies
    /// next to them is not worth reading again.
    fn read_journal_copy_into(
        &self,
        history: &Ext4JournalHistory,
        copy: &BlockCopy,
        block: &mut [u8],
    ) -> anyhow::Result<()> {
        let journal = self.journal_blocks(history.journal_runs());
        let offset = journal.offset(copy.journal_block, block.len())?;
        let read = read_backing_into_direct(journal.image, journal.layout, offset, block)?;
        ensure_whole_block(copy.journal_block, read, block)?;
        if copy.escaped {
            restore_escaped(block);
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
        self.read_journal_copy_into(history, copy, &mut block)?;
        Ok(block)
    }

    /// Where inode `number` is stored: its inode-table block and the byte
    /// offset of the record in that block.
    fn inode_location(&self, number: u64) -> anyhow::Result<(u64, usize)> {
        let (block, offset) = self
            .fs
            .inode_location(inode_number_to_u32(number)?)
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

    /// The journal versions of inode `number`, oldest first (see
    /// [`push_version`] for the ones left out). None when no deleted file can
    /// have had the number.
    fn deleted_versions<'h>(
        &self,
        history: &'h Ext4JournalHistory,
        number: u32,
        tables: &mut TableCopies,
    ) -> anyhow::Result<Cow<'h, [InodeVersion]>> {
        let (table_block, offset) = self.inode_location(u64::from(number))?;
        let mut versions = Vec::new();
        let mut add = |block: &[u8], order, journal_block| match self.inode_from_copy(
            u64::from(number),
            block,
            offset,
            order,
        ) {
            Ok(inode) => {
                let version = InodeVersion {
                    order,
                    journal_block,
                    state: InodeState::of(&inode),
                };
                push_version(&mut versions, 0, version);
            }
            Err(error) => {
                tracing::debug!("journal copy {journal_block} of inode {number} skipped: {error:#}")
            }
        };
        if let Some(block) = tables.earlier(self, history, table_block)? {
            add(block, 0, 0);
        }
        for copy in history.copies(table_block) {
            if let Some(collected) = history.collected(|| self.collect_inode_versions(history)) {
                return Ok(Cow::Borrowed(collected.of(number)));
            }
            add(
                tables.get(self, history, copy)?,
                copy.order,
                copy.journal_block,
            );
        }
        if !versions.is_empty() && !may_be_deleted(&versions, self.live_state(number)) {
            versions.clear();
        }
        Ok(Cow::Owned(versions))
    }

    /// The state of inode `number` as the volume holds it now.
    fn live_state(&self, number: u32) -> Option<InodeState> {
        match self.read_inode(u64::from(number)) {
            Ok(inode) => Some(InodeState::of(&inode)),
            Err(error) => {
                tracing::debug!("live inode {number} unreadable: {error:#}");
                None
            }
        }
    }

    /// The inode a node id reads: the live inode, or for a journal-recovered
    /// id the version its journal block holds.
    pub fn node_inode(&self, id: &str) -> anyhow::Result<Ext4Inode> {
        let (_, number) = parse_ext4_id(canonical_ext4_id(id))
            .ok_or_else(|| anyhow::anyhow!("ext4 id reparse failed: {id}"))?;
        match journal_version_of(id) {
            Some(journal_block) => self.journal_inode_version(
                &self.journal_history(),
                number,
                journal_block,
                &mut TableCopies::default(),
            ),
            None => self.read_inode(number),
        }
    }

    /// The version of inode `number` that `journal_block` holds.
    fn journal_inode_version(
        &self,
        history: &Ext4JournalHistory,
        number: u64,
        journal_block: u32,
        tables: &mut TableCopies,
    ) -> anyhow::Result<Ext4Inode> {
        let (table_block, offset) = self.inode_location(number)?;
        let missing = || {
            anyhow::anyhow!(Failure::not_found(format!(
                "journal block {journal_block} holds no version of inode {number}"
            )))
        };
        if journal_block == 0 {
            let block = self.superseded_block(table_block)?.ok_or_else(missing)?;
            return self.inode_from_copy(number, &block, offset, 0);
        }
        let copy = history
            .copy_in_journal_block(journal_block)
            .filter(|(fs_block, _)| *fs_block == table_block)
            .map(|(_, copy)| copy)
            .ok_or_else(missing)?;
        let block = tables.get(self, history, &copy)?;
        self.inode_from_copy(number, block, offset, copy.order)
    }

    /// `(logical block, filesystem block)` of every block of a journal version
    /// of a directory, or none when its map cannot be read.
    pub(super) fn version_blocks(&self, directory: &RawInode) -> Vec<(u64, u64)> {
        let runs = match self.data_runs(directory) {
            Ok(runs) => runs,
            Err(error) => {
                tracing::debug!(
                    "journal version of directory {} has no usable map: {error:#}",
                    directory.number
                );
                return Vec::new();
            }
        };
        let mut blocks = Vec::new();
        for run in runs {
            let first_logical = run.logical_offset / self.block_size;
            let first_block = (run.physical_offset - self.location.base_offset) / self.block_size;
            for index in 0..run.length.div_ceil(self.block_size) {
                blocks.push((first_logical + index, first_block + index));
            }
        }
        blocks
    }

    /// Deleted entries of directory `number` (inode `directory`, stored in
    /// `blocks`: logical and filesystem block) that only the journal still
    /// names, as nodes of that directory. `in_place` says what the places of
    /// the blocks hold.
    pub(super) fn journal_entries(
        &self,
        number: u64,
        directory: &RawInode,
        blocks: &[(u64, u64)],
        in_place: InPlace,
    ) -> anyhow::Result<Vec<FsNode>> {
        let history = self.journal_history();
        // Most directories were not changed while the journal was written:
        // they cost a lookup per block, nothing is read.
        let mut copied = blocks
            .iter()
            .filter(|(_, fs_block)| {
                in_place == InPlace::Removed || !history.copies(*fs_block).is_empty()
            })
            .peekable();
        if copied.peek().is_none() {
            return Ok(Vec::new());
        }
        let mut search = DeletedSearch {
            volume: self,
            history: &history,
            number,
            identity: incarnation(directory),
            tables: TableCopies::default(),
            candidates: HashMap::new(),
            versions: HashMap::new(),
            sightings: BTreeMap::new(),
        };
        let block_size = self.block_size as usize;
        let mut block = vec![0u8; block_size];
        for &place in copied {
            let copies = history.copies(place.1);
            let mut earlier = match in_place {
                InPlace::Live => self.superseded_block(place.1)?,
                InPlace::Removed => {
                    Some(self.read_partition_range(place.1 * self.block_size, block_size)?)
                        .filter(|bytes| bytes.len() == block_size)
                }
            };
            if earlier.is_some() {
                for copy in copies {
                    self.read_journal_copy_into(&history, copy, &mut block)?;
                    earlier = earlier.filter(|earlier| *earlier != block);
                }
            }
            if let Some(earlier) = earlier {
                search.add_copy(place, 0, &earlier)?;
            }
            for copy in copies {
                self.read_journal_copy_into(&history, copy, &mut block)?;
                search.add_copy(place, copy.order, &block)?;
            }
        }
        Ok(search.into_nodes())
    }
}

fn ensure_whole_block(index: u32, read: usize, block: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(
        read == block.len(),
        Failure::corrupt(format!("short read of journal block {index}"))
    );
    Ok(())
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
