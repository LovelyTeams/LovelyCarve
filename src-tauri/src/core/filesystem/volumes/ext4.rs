//! Read-only Ext4 volume backed by the vendored `ext4-view` crate.
//!
//! `Ext4Volume` keeps the inode-indexed public API the rest of the
//! project relies on (the FsNode tree IDs are `ext4:part:N:inode`),
//! while delegating block extent walking, htree directory lookups,
//! journal replay, inline data, and metadata checksum validation to
//! `ext4_view::Ext4`. The forensic features that `ext4-view` does not
//! cover — timestamp/dtime extraction, deleted-entry recovery from
//! directory slack, physical data-run listing for the hex panel — sit
//! in [`crate::core::filesystem::volumes::ext4_raw`].

use std::sync::Arc;

use ext4_view::{Ext4, Ext4Read, Layout, MemIoError};

use crate::core::common::error::Failure;
use crate::core::evidence::image::find_partition;
use crate::core::evidence::image::DiskImage;
use crate::core::evidence::partitions::lvm2::layout::LinearLayout;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, NodeKind};
use crate::core::filesystem::volumes::ext4_raw::{
    data_runs_from_inode, plan_data_pieces, DataPiece, RawInode,
};
use crate::core::filesystem::volumes::ext4_xattr::Ext4Xattr;
use crate::core::filesystem::volumes::lvm::{read_backing_into, read_backing_range, LvmVolume};

mod directory;
mod inode_versions;
mod journal_entries;
mod range;
mod replay;
mod session;

pub use directory::Ext4DirEntry;
pub use journal_entries::{journal_version_of, JournalHistoryCell};
use range::KeptFiles;
pub use session::{open_ext4_in_session, KeptExt4Volume};

pub type Ext4Inode = RawInode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ext4Source {
    Partition(u8),
    Lvm { part_id: u8, lv_index: usize },
}

pub fn parse_ext4_id(id: &str) -> Option<(Ext4Source, u64)> {
    let mut parts = id.split(':');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("ext4"), Some("part"), Some(part_id), Some(inode), None, None) => Some((
            Ext4Source::Partition(part_id.parse().ok()?),
            inode.parse().ok()?,
        )),
        (Some("ext4"), Some("lvm"), Some(part_id), Some(lv_index), Some(inode), None) => Some((
            Ext4Source::Lvm {
                part_id: part_id.parse().ok()?,
                lv_index: lv_index.parse().ok()?,
            },
            inode.parse().ok()?,
        )),
        _ => None,
    }
}

/// The id of the inode that the id of a recovered entry (`recover:ext4:…`)
/// names; any other id as it is.
pub fn canonical_ext4_id(id: &str) -> &str {
    let Some(node) = id.strip_prefix("recover:") else {
        return id;
    };
    let separators = if node.starts_with("ext4:part:") {
        3
    } else if node.starts_with("ext4:lvm:") {
        4
    } else {
        return id;
    };
    let mut colons = node.match_indices(':').map(|(at, _)| at);
    if colons.nth(separators - 1).is_none() {
        return id;
    }
    &node[..colons.next().unwrap_or(node.len())]
}

pub fn open_ext4_source(image: &Arc<DiskImage>, source: Ext4Source) -> anyhow::Result<Ext4Volume> {
    match source {
        Ext4Source::Partition(part_id) => {
            let partition = find_partition(image, &part_id.to_string())?;
            Ext4Volume::open(
                Arc::clone(image),
                source,
                partition.start_lba * image.sector_size as u64,
                partition.length_lba * image.sector_size as u64,
                format!("part:{part_id}"),
            )
        }
        Ext4Source::Lvm { part_id, lv_index } => {
            let partition = find_partition(image, &part_id.to_string())?;
            let lvm = LvmVolume::open(image, partition)?;
            let lv = lvm.logical_volumes.get(lv_index).ok_or_else(|| {
                anyhow::anyhow!(Failure::not_found(format!(
                    "logical volume not found: lvm:{part_id}:{lv_index}"
                )))
            })?;
            let (base_offset, layout) = lv.reader_geometry()?;
            let location = Location {
                layout,
                base_offset,
                length_bytes: lv.size_bytes,
                root_parent_id: format!("lvm:{part_id}:{lv_index}"),
            };
            Ext4Volume::open_at(Arc::clone(image), source, location)
        }
    }
}

/// Where an ext volume lies.
#[derive(Debug)]
struct Location {
    /// The map of a logical volume in several pieces; `base_offset` then
    /// counts within that volume instead of the image.
    layout: Option<LinearLayout>,
    base_offset: u64,
    length_bytes: u64,
    root_parent_id: String,
}

#[derive(Debug)]
pub struct Ext4Volume {
    image: Arc<DiskImage>,
    location: Arc<Location>,
    fs: Ext4,
    /// What the node ids of this volume start with.
    node_prefix: String,
    block_size: u64,
    /// The journal's copies of this volume's blocks, read on first use.
    /// [`open_ext4_in_session`] shares one cell per volume for the session.
    journal_history: JournalHistoryCell,
    kept_files: KeptFiles,
}

impl Ext4Volume {
    /// Open the volume in `length_bytes` of the image at `base_offset`.
    pub fn open(
        image: Arc<DiskImage>,
        source: Ext4Source,
        base_offset: u64,
        length_bytes: u64,
        root_parent_id: String,
    ) -> anyhow::Result<Self> {
        let location = Location {
            layout: None,
            base_offset,
            length_bytes,
            root_parent_id,
        };
        Self::open_at(image, source, location)
    }

    fn open_at(
        image: Arc<DiskImage>,
        source: Ext4Source,
        location: Location,
    ) -> anyhow::Result<Self> {
        let location = Arc::new(location);
        let reader = ImageSliceReader::new(&image, &location);
        let fs = Ext4::load(Box::new(reader))
            .map_err(|err| anyhow::anyhow!("ext4 load failed: {err}"))?;
        if let Some(problem) = fs.layout().journal_problem() {
            tracing::warn!(
                "the journal of {}, which was not unmounted, cannot be replayed completely: {problem}",
                location.root_parent_id
            );
        }
        Ok(Self::new(image, source, location, fs))
    }

    /// Open a volume that was opened before, with the `layout` of its
    /// filesystem.
    fn with_layout(
        image: Arc<DiskImage>,
        source: Ext4Source,
        location: Arc<Location>,
        layout: Arc<Layout>,
    ) -> Self {
        let reader = ImageSliceReader::new(&image, &location);
        let fs = Ext4::with_layout(layout, Box::new(reader));
        Self::new(image, source, location, fs)
    }

    fn new(image: Arc<DiskImage>, source: Ext4Source, location: Arc<Location>, fs: Ext4) -> Self {
        Self {
            image,
            location,
            block_size: u64::from(fs.block_size()),
            fs,
            node_prefix: match source {
                Ext4Source::Partition(part_id) => format!("ext4:part:{part_id}:"),
                Ext4Source::Lvm { part_id, lv_index } => format!("ext4:lvm:{part_id}:{lv_index}:"),
            },
            journal_history: JournalHistoryCell::default(),
            kept_files: KeptFiles::default(),
        }
    }

    pub fn base_offset(&self) -> u64 {
        self.location.base_offset
    }

    /// Filesystem identity, feature masks, counts and mount history.
    pub fn volume_info(&self) -> anyhow::Result<ext4_view::VolumeInfo> {
        self.fs
            .volume_info()
            .map_err(|error| anyhow::anyhow!("ext volume information: {error}"))
    }

    /// Internal journal inode; external journals have no usable internal inode.
    pub fn journal_inode(&self) -> anyhow::Result<Option<u64>> {
        let number = self.volume_info()?.journal_inode;
        Ok((number != 0).then_some(u64::from(number)))
    }

    /// Unallocated bytes from the superblock's free block count.
    pub fn free_bytes(&self) -> anyhow::Result<u64> {
        self.volume_info()?
            .free_block_count
            .checked_mul(self.block_size)
            .ok_or_else(|| anyhow::anyhow!(Failure::corrupt("ext4 free byte count overflow")))
    }

    /// Read the symlink target as stored, without resolving or following it. Fast symlinks keep up
    /// to 60 target bytes in the inode's i_block. As in `ext4_inode_is_fast_symlink`, identify them
    /// by checking for zero `i_blocks` after subtracting extended attribute blocks. Slow symlinks
    /// use data blocks accessed through the existing extent or direct-block mapping. Return `None`
    /// if the target cannot be read reliably, such as when encrypted or apparently corrupt. In that
    /// case the file list omits the target.
    pub fn symlink_target(&self, inode: &Ext4Inode) -> Option<String> {
        const EXT4_ENCRYPT_FL: u32 = 0x0000_0800;

        if inode.kind() != NodeKind::Symlink {
            return None;
        }
        // An fscrypt symlink stores ciphertext with a two-byte length header in i_block or a data
        // block. Omit it rather than displaying ciphertext as a path.
        if inode.flags & EXT4_ENCRYPT_FL != 0 {
            return None;
        }
        let len = inode.size as usize;
        // The kernel's ext4_symlink rejects targets larger than one block. Larger data is corrupt.
        if len == 0 || len as u64 > self.block_size || len > 4096 {
            return None;
        }
        let ea_blocks = if inode.file_acl != 0 {
            // The kernel checks cluster size under bigalloc. Approximate it with block size here.
            // The non-extent guard below rejects invalid fallback reads if this misclassifies a
            // fast symlink as slow.
            (self.block_size >> 9) as u32
        } else {
            0
        };
        let is_fast = inode.blocks_lo.saturating_sub(ea_blocks) == 0;
        let bytes = if inode.is_inline_data() && inode.journal_order.is_some() {
            journal_entries::journal_inline_bytes(inode).ok()?.to_vec()
        } else if inode.is_inline_data() {
            self.fs
                .read_link_inode(inode_number_to_u32(inode.number).ok()?)
                .ok()?
                .as_ref()
                .to_vec()
        } else if len <= 60 && is_fast {
            inode.block[..len].to_vec()
        } else {
            // Slow symlinks. Avoid falling back to direct blocks for a non-extent inode with a
            // target small enough to be inline (≤60 bytes). For a misclassified fast symlink,
            // i_block holds path bytes or cluster bookkeeping, not block pointers.
            if len <= 60 && !inode.uses_extents() {
                return None;
            }
            let runs = self.data_runs(inode).ok()?;
            let run = runs.first()?;
            if run.logical_offset != 0 || (run.length as usize) < len {
                return None; // A missing or partial first block cannot contain the complete target.
            }
            read_backing_range(
                &self.image,
                self.location.layout.as_ref(),
                run.physical_offset,
                len,
            )
            .ok()?
        };
        let target = String::from_utf8_lossy(&bytes);
        let trimmed = target.trim_end_matches('\0');
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    pub fn read_inode(&self, inode_number: u64) -> anyhow::Result<Ext4Inode> {
        if inode_number == 0 {
            anyhow::bail!(Failure::corrupt("invalid ext4 inode 0"));
        }
        let idx = inode_number_to_u32(inode_number)?;
        self.fs
            .with_raw_inode(idx, |bytes| RawInode::parse(inode_number, bytes))
            .map_err(|err| anyhow::anyhow!("read_raw_inode {inode_number}: {err}"))?
    }

    /// Read checked attributes, including values stored in EA inodes.
    pub fn extended_attributes(&self, inode_number: u64) -> anyhow::Result<Vec<Ext4Xattr>> {
        self.fs
            .extended_attributes(inode_number_to_u32(inode_number)?)
            .map_err(|error| anyhow::anyhow!("ext4 inode {inode_number} attributes: {error}"))
    }

    pub fn read_inode_data(&self, inode: &Ext4Inode, max_bytes: usize) -> anyhow::Result<Vec<u8>> {
        self.read_inode_range(inode, 0, max_bytes)
    }

    pub fn physical_data_runs(&self, inode: &Ext4Inode) -> anyhow::Result<Vec<FsDataRun>> {
        crate::core::filesystem::volumes::lvm::physical_runs(
            self.location.layout.as_ref(),
            self.data_runs(inode)?,
        )
    }

    pub fn data_runs(&self, inode: &Ext4Inode) -> anyhow::Result<Vec<FsDataRun>> {
        let runs = self.runs_in_place(inode)?;
        match inode.journal_order {
            Some(_) => Ok(runs),
            None => self.replayed_runs(runs),
        }
    }

    /// The runs of the blocks that the inode maps.
    fn runs_in_place(&self, inode: &Ext4Inode) -> anyhow::Result<Vec<FsDataRun>> {
        // A journal version maps its extent tree and indirect blocks as the
        // journal held them at its commit; blocks it did not log are read
        // where they are.
        let history = inode
            .journal_order
            .map(|order| (self.journal_history(), order));
        let runs = data_runs_from_inode(
            inode,
            self.location.base_offset,
            self.block_size,
            |offset| {
                let block = offset / self.block_size;
                match &history {
                    Some((history, order)) => match history.copy_at(block, *order) {
                        Some(copy) => self.read_journal_copy(history, &copy),
                        None => self.read_partition_range(offset, self.block_size as usize),
                    },
                    None => self.read_block(block),
                }
            },
        )?;
        let volume_end = self
            .location
            .base_offset
            .checked_add(self.location.length_bytes)
            .ok_or_else(|| anyhow::anyhow!(Failure::corrupt("ext4 volume boundary overflow")))?
            .min(self.image.len());
        for run in &runs {
            if run.physical_offset < self.location.base_offset
                || run
                    .physical_offset
                    .checked_add(run.length)
                    .is_none_or(|end| end > volume_end)
            {
                anyhow::bail!("ext4 inode {} data run exceeds the volume", inode.number);
            }
        }
        Ok(runs)
    }

    /// Stream by `data_runs` with a bulk read for each data run. Fill holes with zeroes to match
    /// ext4-view's read semantics.
    ///
    /// ext4-view's `File::read_bytes` via `open_inode_by_index` reads at most the remainder of one
    /// block per call. A 1 MiB request becomes 256 random reads through wrapped sources such as
    /// VMDK and E01. Per-read overhead dominates full-disk searches with many small files. Reading
    /// by extent reduces this to one source read per run.
    ///
    /// Allocate one `min(chunk_size, file_size)` buffer for both data and holes. Allocating and
    /// clearing a 4 MiB buffer for each of hundreds of thousands of small files is expensive.
    pub fn stream_inode_data<F>(
        &self,
        inode: &Ext4Inode,
        chunk_size: usize,
        mut visitor: F,
    ) -> anyhow::Result<u64>
    where
        F: FnMut(&[u8]) -> anyhow::Result<()>,
    {
        if inode.size == 0 {
            return Ok(0);
        }
        if inode.flags & 0x800 != 0 {
            anyhow::bail!("ext4 inode {} is encrypted", inode.number);
        }
        if inode.is_inline_data() && inode.journal_order.is_some() {
            let bytes = journal_entries::journal_inline_bytes(inode)?;
            visitor(bytes)?;
            return Ok(bytes.len() as u64);
        }
        if inode.is_inline_data() {
            // The checked reader assembles inline content from i_block and system.data.
            let idx = inode_number_to_u32(inode.number)?;
            let mut file = self
                .fs
                .open_inode_by_index(idx)
                .map_err(|err| anyhow::anyhow!("open inode {}: {err}", inode.number))?;
            let mut buf = vec![0u8; chunk_size.max(4096)];
            let mut total = 0u64;
            loop {
                let read = file
                    .read_bytes(&mut buf)
                    .map_err(|err| anyhow::anyhow!("stream inode {}: {err}", inode.number))?;
                if read == 0 {
                    break;
                }
                visitor(&buf[..read])?;
                total += read as u64;
            }
            if total != inode.size {
                anyhow::bail!("ext4 inode {} ended before EOF", inode.number);
            }
            return Ok(total);
        }
        let runs = self.data_runs(inode)?;
        let slab = u64::try_from(chunk_size.max(4096))?.min(inode.size);
        let mut buf = vec![0u8; usize::try_from(slab)?];
        // Track whether the buffer is already zeroed to reuse it for consecutive hole chunks.
        let mut buf_zeroed = true;
        let mut total = 0u64;
        for piece in plan_data_pieces(&runs, inode.size, self.image.len()) {
            let mut remaining = piece.len();
            let mut physical = match piece {
                DataPiece::Data { physical, .. } => Some(physical),
                DataPiece::Zero(_) => None,
            };
            while remaining > 0 {
                let part = usize::try_from(remaining.min(slab))?;
                match physical.as_mut() {
                    Some(offset) => {
                        let read = read_backing_into(
                            &self.image,
                            self.location.layout.as_ref(),
                            *offset,
                            &mut buf[..part],
                        )?;
                        // Treat a short read from an allocated range as incomplete.
                        if read != part {
                            anyhow::bail!("short ext4 inode {} stream read", inode.number);
                        }
                        *offset += part as u64;
                        buf_zeroed = false;
                    }
                    None if !buf_zeroed => {
                        buf.fill(0);
                        buf_zeroed = true;
                    }
                    None => {}
                }
                visitor(&buf[..part])?;
                total += part as u64;
                remaining -= part as u64;
            }
        }
        Ok(total)
    }

    fn read_partition_range(&self, offset: u64, len: usize) -> anyhow::Result<Vec<u8>> {
        if offset >= self.location.length_bytes {
            return Ok(Vec::new());
        }
        let len = (self.location.length_bytes - offset).min(len as u64) as usize;
        read_backing_range(
            &self.image,
            self.location.layout.as_ref(),
            self.location.base_offset + offset,
            len,
        )
    }

    fn node_id(&self, inode: u64) -> String {
        format!("{}{inode}", self.node_prefix)
    }
}

fn inode_number_to_u32(inode_number: u64) -> anyhow::Result<u32> {
    u32::try_from(inode_number)
        .map_err(|_| anyhow::anyhow!("inode {inode_number} does not fit in u32"))
}

/// Least metadata read at once from a source that keeps nothing around it.
const UNCACHED_READ_BYTES: u32 = 32 * 1024;

/// Adapter that lets `ext4-view` read straight out of the `DiskImage`
/// abstraction. Reads are clipped to `[base_offset, base_offset +
/// length_bytes)` so the library stays inside the partition / LV slice
/// it was opened on.
struct ImageSliceReader {
    image: Arc<DiskImage>,
    location: Arc<Location>,
}

impl ImageSliceReader {
    fn new(image: &Arc<DiskImage>, location: &Arc<Location>) -> Self {
        Self {
            image: Arc::clone(image),
            location: Arc::clone(location),
        }
    }
}

impl Ext4Read for ImageSliceReader {
    fn min_read_len(&self) -> u32 {
        if self.image.answers_small_reads() {
            0
        } else {
            UNCACHED_READ_BYTES
        }
    }

    fn read(
        &mut self,
        start_byte: u64,
        dst: &mut [u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        let read_len = dst.len();
        let Location {
            layout,
            base_offset,
            length_bytes,
            ..
        } = self.location.as_ref();
        let out_of_range = || MemIoError::new(start_byte, read_len, *length_bytes);
        let end = start_byte
            .checked_add(read_len as u64)
            .ok_or_else(out_of_range)?;
        if end > *length_bytes {
            return Err(out_of_range().into());
        }
        // Read straight into the caller's buffer: every inode, extent-tree and
        // directory-block read of a filesystem walk or scan comes through here.
        let filled = read_backing_into(&self.image, layout.as_ref(), base_offset + start_byte, dst)
            .map_err(
                |err| -> Box<dyn std::error::Error + Send + Sync + 'static> {
                    Box::new(std::io::Error::other(err.to_string()))
                },
            )?;
        if filled != read_len {
            return Err(out_of_range().into());
        }
        Ok(())
    }
}
