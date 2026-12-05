//! Raw on-disk Ext4 helpers for forensic features that ext4-view does not
//! expose — timestamp/dtime extraction, deleted-entry recovery from
//! directory-block slack, physical extent listing for the data-runs view in
//! the hex panel, and the logical piece plan ([`plan_data_pieces`]) shared by
//! the streamed and ranged content readers. Everything here works in raw
//! bytes; the happy path goes through [`ext4_view::Ext4`] in `ext4_volume.rs`.

use crate::core::common::error::Failure;
use crate::core::common::utc_time;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, Mactb, NodeKind};

const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const EXT4_INLINE_DATA_FL: u32 = 0x1000_0000;
const EXT4_EXTENT_MAGIC: u16 = 0xF30A;
const XATTR_MAGIC: u32 = 0xEA02_0000;

/// Parsed view over the 256-byte raw inode payload that
/// [`ext4_view::Ext4::with_raw_inode`] hands out. Keeps the exact field semantics
/// the previous hand-rolled walker exposed so the rest of the project
/// can keep depending on `Ext4Inode` without churn.
#[derive(Debug, Clone)]
pub struct RawInode {
    pub number: u64,
    pub mode: u16,
    pub links_count: u16,
    pub size: u64,
    pub atime: u32,
    pub ctime: u32,
    pub mtime: u32,
    pub dtime: u32,
    pub flags: u32,
    /// `i_blocks_lo` counts allocated 512-byte sectors for fast-symlink detection.
    pub blocks_lo: u32,
    /// `i_file_acl_lo` points to the extended attribute block. Subtract its usage from the sector
    /// count when present.
    pub file_acl: u32,
    /// `i_file_acl_high` contains the high 16 bits of the extended attribute block pointer on
    /// 64-bit filesystems.
    pub file_acl_high: u16,
    /// `i_extra_isize` gives the size of the extra fields after the 128-byte base inode. The inline
    /// xattr header follows those fields.
    pub extra_isize: u16,
    /// The in-inode extended attribute table is present: its magic follows the
    /// extra fields (the same test ext4-view applies before parsing it).
    pub inline_xattrs: bool,
    pub block: [u8; 60],
    pub uid: u32,
    pub gid: u32,
    pub atime_extra: Option<u32>,
    pub ctime_extra: Option<u32>,
    pub mtime_extra: Option<u32>,
    pub crtime: Option<u32>,
    pub crtime_extra: Option<u32>,
    /// `i_generation`: a new value each time the inode number is allocated.
    pub generation: u32,
    /// Set when this is a version read from a journal copy of the inode
    /// table, or from the table itself while that is out of date: the commit
    /// order of that copy. Its extent tree and indirect blocks are then mapped
    /// as the journal held them at that commit, and its inline data comes from
    /// these bytes, not from the live inode.
    pub journal_order: Option<u32>,
}

impl RawInode {
    /// Parse raw inode bytes.
    pub fn parse(inode_number: u64, bytes: &[u8]) -> anyhow::Result<Self> {
        let mode = read_u16(bytes, 0)?;
        let links_count = read_u16(bytes, 26).unwrap_or(0);
        let size_lo = read_u32(bytes, 4)? as u64;
        let size_hi = read_u32(bytes, 108).unwrap_or(0) as u64;
        let flags = read_u32(bytes, 32)?;
        if bytes.len() < 100 {
            anyhow::bail!("raw inode shorter than 100 bytes: {}", bytes.len());
        }
        let mut block = [0u8; 60];
        block.copy_from_slice(&bytes[40..100]);

        let extra_isize = read_u16(bytes, 128).unwrap_or(0);
        let extra_end = 128 + usize::from(extra_isize);
        if extra_end > bytes.len() {
            anyhow::bail!(Failure::corrupt("invalid ext4 extra inode size"));
        }
        let inline_xattrs =
            extra_isize != 0 && read_u32(bytes, extra_end).is_ok_and(|magic| magic == XATTR_MAGIC);
        let extra = |offset: usize| {
            (offset + 4 <= extra_end)
                .then(|| read_u32(bytes, offset).ok())
                .flatten()
        };
        Ok(Self {
            uid: u32::from(read_u16(bytes, 2)?)
                | (u32::from(read_u16(bytes, 120).unwrap_or(0)) << 16),
            gid: u32::from(read_u16(bytes, 24)?)
                | (u32::from(read_u16(bytes, 122).unwrap_or(0)) << 16),
            atime_extra: extra(140),
            ctime_extra: extra(132),
            mtime_extra: extra(136),
            crtime: extra(144),
            crtime_extra: extra(148),
            generation: read_u32(bytes, 100).unwrap_or(0),
            journal_order: None,
            number: inode_number,
            mode,
            links_count,
            size: size_lo | (size_hi << 32),
            atime: read_u32(bytes, 8)?,
            ctime: read_u32(bytes, 12)?,
            mtime: read_u32(bytes, 16)?,
            dtime: read_u32(bytes, 20)?,
            flags,
            blocks_lo: read_u32(bytes, 28).unwrap_or(0),
            file_acl: read_u32(bytes, 104).unwrap_or(0),
            file_acl_high: read_u16(bytes, 118).unwrap_or(0),
            extra_isize,
            inline_xattrs,
            block,
        })
    }

    pub fn kind(&self) -> NodeKind {
        match self.mode & 0xF000 {
            0x4000 => NodeKind::Dir,
            0x8000 => NodeKind::File,
            0xA000 => NodeKind::Symlink,
            _ => NodeKind::Unallocated,
        }
    }

    pub fn timestamps(&self) -> Mactb {
        Mactb {
            modified: unix_ts(self.mtime, self.mtime_extra),
            accessed: unix_ts(self.atime, self.atime_extra),
            created: None,
            mft_changed: unix_ts(self.ctime, self.ctime_extra),
            birth: self
                .crtime
                .and_then(|seconds| unix_ts(seconds, self.crtime_extra)),
        }
    }

    pub fn uses_extents(&self) -> bool {
        self.flags & EXT4_EXTENTS_FL != 0
    }

    /// Inline file data is stored in i_block without allocating data blocks.
    pub fn is_inline_data(&self) -> bool {
        self.flags & EXT4_INLINE_DATA_FL != 0
    }

    pub fn xattr_block(&self) -> u64 {
        self.file_acl as u64 | ((self.file_acl_high as u64) << 32)
    }

    /// Whether the inode can carry extended attributes: an in-inode table or
    /// an attribute block. `false` is definite, so callers can skip reading
    /// attributes; `true` still needs the checked reader.
    pub fn may_have_xattrs(&self) -> bool {
        self.inline_xattrs || self.file_acl != 0 || self.file_acl_high != 0
    }
}

/// Single physical extent: a `len_blocks` run of contiguous filesystem
/// blocks starting at `physical_block`, mapped to the file's logical
/// position `logical_block`.
#[derive(Debug, Clone, Copy)]
pub struct PhysExtent {
    pub logical_block: u32,
    pub physical_block: u64,
    pub len_blocks: u16,
    pub unwritten: bool,
}

/// Walk the extent tree rooted at the inode's i_block area. Returns the
/// flattened list of leaf extents. Tree depth is capped at 5 to keep
/// pathological images from looping forever.
pub fn extents_from_tree<F>(
    node: &[u8],
    depth: u16,
    block_size: u64,
    mut load_block: F,
) -> anyhow::Result<Vec<PhysExtent>>
where
    F: FnMut(u64) -> anyhow::Result<Vec<u8>>,
{
    extents_from_tree_inner(node, depth, block_size, &mut load_block)
}

fn extents_from_tree_inner<F>(
    node: &[u8],
    depth: u16,
    block_size: u64,
    load_block: &mut F,
) -> anyhow::Result<Vec<PhysExtent>>
where
    F: FnMut(u64) -> anyhow::Result<Vec<u8>>,
{
    if depth > 5 {
        anyhow::bail!("ext4 extent tree is too deep");
    }
    if read_u16(node, 0)? != EXT4_EXTENT_MAGIC {
        anyhow::bail!(Failure::corrupt("invalid ext4 extent header"));
    }
    let entries = read_u16(node, 2)? as usize;
    let tree_depth = read_u16(node, 6)?;
    let capacity = read_u16(node, 4)? as usize;
    if entries > capacity || 12 + entries * 12 > node.len() || tree_depth > 5 {
        anyhow::bail!(Failure::corrupt("invalid ext4 extent entries or depth"));
    }
    let mut out = Vec::new();

    if tree_depth == 0 {
        for i in 0..entries {
            let off = 12 + i * 12;
            if off + 12 > node.len() {
                break;
            }
            let len_raw = read_u16(node, off + 4)?;
            if len_raw == 0 {
                anyhow::bail!("zero-length ext4 extent");
            }
            out.push(PhysExtent {
                logical_block: read_u32(node, off)?,
                physical_block: ((read_u16(node, off + 6)? as u64) << 32)
                    | read_u32(node, off + 8)? as u64,
                len_blocks: if len_raw > 0x8000 {
                    len_raw - 0x8000
                } else {
                    len_raw
                },
                unwritten: len_raw > 0x8000,
            });
        }
    } else {
        for i in 0..entries {
            let off = 12 + i * 12;
            if off + 12 > node.len() {
                break;
            }
            let leaf = read_u32(node, off + 4)? as u64 | ((read_u16(node, off + 8)? as u64) << 32);
            let child = load_block(leaf.checked_mul(block_size).ok_or_else(|| {
                anyhow::anyhow!(Failure::corrupt("ext4 extent offset overflow"))
            })?)?;
            if read_u16(&child, 6)?.checked_add(1) != Some(tree_depth) {
                anyhow::bail!("ext4 extent child depth mismatch");
            }
            out.extend(extents_from_tree_inner(
                &child,
                depth + 1,
                block_size,
                load_block,
            )?);
        }
    }

    Ok(out)
}

/// Build the visible-region data runs reported through the hex panel.
/// Output is in logical order. `physical_offset` is absolute within the
/// disk image, so the hex view can read directly without going back
/// through the volume layer.
pub fn data_runs_from_inode<F>(
    inode: &RawInode,
    base_offset: u64,
    block_size: u64,
    mut load_block: F,
) -> anyhow::Result<Vec<FsDataRun>>
where
    F: FnMut(u64) -> anyhow::Result<Vec<u8>>,
{
    if inode.size == 0 || inode.is_inline_data() {
        return Ok(Vec::new());
    }

    let mut runs = Vec::new();
    if inode.uses_extents() {
        for extent in extents_from_tree_inner(&inode.block, 0, block_size, &mut load_block)? {
            if extent.unwritten {
                continue;
            }
            let logical_offset = extent.logical_block as u64 * block_size;
            if logical_offset >= inode.size {
                continue;
            }
            let extent_len = extent.len_blocks as u64 * block_size;
            runs.push(FsDataRun {
                logical_offset,
                physical_offset: extent
                    .physical_block
                    .checked_mul(block_size)
                    .and_then(|offset| base_offset.checked_add(offset))
                    .ok_or_else(|| {
                        anyhow::anyhow!(Failure::corrupt("ext4 physical extent offset overflow"))
                    })?,
                length: extent_len.min(inode.size - logical_offset),
            });
        }
    } else {
        runs = crate::core::filesystem::volumes::ext4_block_map::data_runs(
            inode,
            base_offset,
            block_size,
            &mut load_block,
        )?;
    }

    runs.sort_by_key(|run| run.logical_offset);
    Ok(runs)
}

/// One recovered slack-space directory entry. The caller turns this into
/// an `FsNode` — we keep the type plain here so the forensic logic stays
/// independent of the node format.
#[derive(Debug, Clone)]
pub struct SlackEntry {
    pub child_inode: u64,
    pub name: String,
    pub file_type: u8,
    pub slot_offset: usize,
}

/// Walk a single directory block scanning the gap between
/// `align4(8 + name_len)` and `rec_len` for partially-overwritten entries
/// of deleted children, and add them to `found` (best-effort, name-validating).
pub fn slack_entries(block: &[u8], found: &mut Vec<SlackEntry>) {
    let mut pos = 0usize;
    while pos + 8 <= block.len() {
        let rec_len = match block.get(pos + 4..pos + 6) {
            Some(&[a, b]) => u16::from_le_bytes([a, b]) as usize,
            _ => break,
        };
        let name_len = block[pos + 6] as usize;
        if rec_len < 8 || pos + rec_len > block.len() {
            break;
        }

        let actual_len = align4(8 + name_len);
        if rec_len > actual_len + 8 {
            slack_walk(block, pos + actual_len, pos + rec_len, found);
        }

        pos += rec_len;
    }
}

fn slack_walk(block: &[u8], start: usize, end: usize, found: &mut Vec<SlackEntry>) {
    let mut cursor = start;
    while cursor + 8 <= end {
        // Most of the space was never used: no entry starts in zeroes.
        let unused = block[cursor..end]
            .as_chunks::<32>()
            .0
            .iter()
            .take_while(|bytes| **bytes == [0; 32])
            .count();
        if unused > 0 {
            cursor += unused * 32;
            continue;
        }
        let child_inode = u32::from_le_bytes([
            block[cursor],
            block[cursor + 1],
            block[cursor + 2],
            block[cursor + 3],
        ]) as u64;
        let rec_len = u16::from_le_bytes([block[cursor + 4], block[cursor + 5]]) as usize;
        let name_len = block[cursor + 6] as usize;
        let file_type = block[cursor + 7];

        if child_inode == 0
            || rec_len < 8
            || cursor + rec_len > end
            || name_len == 0
            || name_len > rec_len.saturating_sub(8)
            || !matches!(file_type, 1 | 2 | 7)
        {
            cursor += 4;
            continue;
        }

        let raw_name = &block[cursor + 8..cursor + 8 + name_len];
        if !looks_like_filename(raw_name) {
            cursor += 4;
            continue;
        }
        if !matches!(raw_name, b"." | b"..") {
            found.push(SlackEntry {
                child_inode,
                name: String::from_utf8_lossy(raw_name).into_owned(),
                file_type,
                slot_offset: cursor,
            });
        }
        cursor += rec_len.max(4);
    }
}

fn unix_ts(value: u32, extra: Option<u32>) -> Option<String> {
    if value == 0 && extra.unwrap_or(0) == 0 {
        return None;
    }
    let seconds = i64::from(i32::from_le_bytes(value.to_le_bytes()))
        + (i64::from(extra.unwrap_or(0) & 3) << 32);
    utc_time::rfc3339(seconds, extra.unwrap_or(0) >> 2)
}

fn read_u16(bytes: &[u8], offset: usize) -> anyhow::Result<u16> {
    Ok(u16::from_le_bytes(
        bytes
            .get(offset..offset + 2)
            .ok_or_else(|| anyhow::anyhow!("short ext4 read"))?
            .try_into()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> anyhow::Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset + 4)
            .ok_or_else(|| anyhow::anyhow!("short ext4 read"))?
            .try_into()?,
    ))
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

pub(crate) fn looks_like_filename(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 255
        && bytes.iter().all(|byte| {
            matches!(*byte, 0x20..=0x7e | 0x80..=0xff) && *byte != b'/' && *byte != 0x7f
        })
}

/// One contiguous span of logical bytes, either a hole that reads as zeroes or data starting at
/// absolute image offset `physical`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DataPiece {
    Zero(u64),
    Data { physical: u64, len: u64 },
}

impl DataPiece {
    pub(crate) fn len(self) -> u64 {
        match self {
            Self::Zero(len) | Self::Data { len, .. } => len,
        }
    }
}

/// Expand extent runs into adjacent logical spans with a total length of exactly `size`. Streaming
/// and random reads share this mapping and return the same bytes.
///
/// - Read inter-run and trailing holes as zeroes.
/// - Clip ranges that cross `image_len` and fill the resulting gap with the following hole.
/// - Add runs by logical start. A corrupted tree with overlapping runs never moves the logical
///   cursor backward. Append the next run after bytes already emitted, matching the streaming
///   reader's historical behavior.
pub(crate) fn plan_data_pieces(runs: &[FsDataRun], size: u64, image_len: u64) -> Vec<DataPiece> {
    let mut pieces = Vec::with_capacity(runs.len() * 2 + 1);
    let mut logical = 0u64;
    for run in runs {
        if run.logical_offset > logical {
            let hole = (run.logical_offset - logical).min(size - logical);
            if hole > 0 {
                pieces.push(DataPiece::Zero(hole));
            }
            logical += hole;
        }
        if logical >= size {
            break;
        }
        let len = run
            .length
            .min(size - logical)
            .min(image_len.saturating_sub(run.physical_offset));
        if len > 0 {
            pieces.push(DataPiece::Data {
                physical: run.physical_offset,
                len,
            });
            logical += len;
        }
    }
    if logical < size {
        pieces.push(DataPiece::Zero(size - logical));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_entries_are_found_anywhere_in_the_unused_space() {
        fn put(block: &mut [u8], offset: usize, inode: u32, name: &[u8], length: usize) {
            block[offset..offset + 4].copy_from_slice(&inode.to_le_bytes());
            block[offset + 4..offset + 6].copy_from_slice(&(length as u16).to_le_bytes());
            block[offset + 6..offset + 8].copy_from_slice(&[name.len() as u8, 1]);
            block[offset + 8..offset + 8 + name.len()].copy_from_slice(name);
        }
        let mut block = vec![0u8; 4096];
        put(&mut block, 0, 2, b".", 4096);
        let mut expected = Vec::new();
        let mut offset = 12;
        for (inode, gap) in (100u32..).zip([0, 4, 20, 28, 32, 36, 60, 64, 68, 512, 1004]) {
            let name = format!("removed-{inode}.txt");
            let length = align4(8 + name.len());
            offset += gap;
            put(&mut block, offset, inode, name.as_bytes(), length);
            expected.push((inode, name, 1, offset));
            offset += length;
        }
        let mut found = Vec::new();
        slack_entries(&block, &mut found);
        let found: Vec<_> = found
            .into_iter()
            .map(|entry| {
                (
                    entry.child_inode as u32,
                    entry.name,
                    entry.file_type,
                    entry.slot_offset,
                )
            })
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn extent_length_boundary_distinguishes_initialized_and_unwritten() {
        let mut node = [0; 60];
        node[..2].copy_from_slice(&EXT4_EXTENT_MAGIC.to_le_bytes());
        node[2..4].copy_from_slice(&2u16.to_le_bytes());
        node[4..6].copy_from_slice(&4u16.to_le_bytes());
        node[16..18].copy_from_slice(&0x8000u16.to_le_bytes());
        node[28..30].copy_from_slice(&0x8001u16.to_le_bytes());
        let extents = extents_from_tree(&node, 0, 1024, |_| unreachable!()).unwrap();
        assert_eq!(
            extents
                .into_iter()
                .map(|extent| (extent.len_blocks, extent.unwritten))
                .collect::<Vec<_>>(),
            [(32768, false), (1, true)]
        );
        node[6..8].copy_from_slice(&1u16.to_le_bytes());
        assert!(extents_from_tree(&node, 0, 1024, |_| {
            let mut child = vec![0; 1024];
            child[6..8].copy_from_slice(&u16::MAX.to_le_bytes());
            Ok(child)
        })
        .is_err());
    }

    fn run(logical_offset: u64, physical_offset: u64, length: u64) -> FsDataRun {
        FsDataRun {
            logical_offset,
            physical_offset,
            length,
        }
    }

    #[test]
    fn plan_fills_holes_between_runs_and_at_the_tail() {
        let runs = [run(4096, 1_000_000, 4096), run(16384, 2_000_000, 4096)];
        assert_eq!(
            plan_data_pieces(&runs, 24_000, u64::MAX),
            vec![
                DataPiece::Zero(4096),
                DataPiece::Data {
                    physical: 1_000_000,
                    len: 4096
                },
                DataPiece::Zero(8192),
                DataPiece::Data {
                    physical: 2_000_000,
                    len: 4096
                },
                DataPiece::Zero(3520),
            ]
        );
    }

    #[test]
    fn plan_clips_the_last_run_to_the_file_size() {
        let runs = [run(0, 8192, 8192)];
        assert_eq!(
            plan_data_pieces(&runs, 5000, u64::MAX),
            vec![DataPiece::Data {
                physical: 8192,
                len: 5000
            }]
        );
    }

    #[test]
    fn plan_zero_fills_bytes_past_the_image_end() {
        // Half the first run lies outside the image. Read the available bytes, fill the hole before
        // the next run with zeroes, and preserve later logical offsets.
        let runs = [run(0, 6000, 4096), run(8192, 100, 4096)];
        assert_eq!(
            plan_data_pieces(&runs, 12_288, 8000),
            vec![
                DataPiece::Data {
                    physical: 6000,
                    len: 2000
                },
                DataPiece::Zero(6192),
                DataPiece::Data {
                    physical: 100,
                    len: 4096
                },
            ]
        );
    }

    #[test]
    fn plan_continues_overlapping_runs_after_emitted_bytes() {
        // Overlapping runs in a corrupt extent tree do not move the cursor backward. Append the
        // second run after the bytes emitted for the first.
        let runs = [run(0, 1000, 4096), run(2048, 9000, 4096)];
        assert_eq!(
            plan_data_pieces(&runs, 10_000, u64::MAX),
            vec![
                DataPiece::Data {
                    physical: 1000,
                    len: 4096
                },
                DataPiece::Data {
                    physical: 9000,
                    len: 4096
                },
                DataPiece::Zero(1808),
            ]
        );
    }

    #[test]
    fn plan_of_a_run_less_file_is_one_hole() {
        assert_eq!(
            plan_data_pieces(&[], 4096, u64::MAX),
            vec![DataPiece::Zero(4096)]
        );
        assert_eq!(plan_data_pieces(&[], 0, u64::MAX), Vec::new());
    }
}
