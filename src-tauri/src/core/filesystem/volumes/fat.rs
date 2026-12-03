//! Read-only FAT (FAT12 / FAT16 / FAT32) volume adapter built on the
//! vendored `fatfs` crate.
//!
//! Each backend operation instantiates a fresh `fatfs::FileSystem` over a
//! transient cursor against the partition slice (mirrors `core::ntfs_volume`).
//! The volume keeps what it would otherwise read again for every directory and
//! every range of a file: the allocation table and where files lie.
//!
//! Node IDs encode the absolute UTF-8 path inside the volume as hex bytes:
//! `fat:part:{N}:{hex(/path/to/entry)}`. The empty-hex form denotes the
//! partition root and is never emitted directly — the partition node itself
//! stands in for the root.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, Result};
use chrono::NaiveDate;
use parking_lot::Mutex;

mod read;
pub use read::{FatFileMetadata, FatVolumeMetadata};
#[cfg(test)]
mod tests;
use fatfs::{Date as FatDate, DateTime as FatDateTime, FsOptions, StdIoWrapper};

use crate::core::common::error::Failure;
use crate::core::evidence::image::find_partition;
use crate::core::evidence::image::{DiskImage, Partition, Traced};
use crate::core::evidence::partitions::fat::recover_fat32_boot_sector;
use crate::core::evidence::partitions::PartitionSlice;
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb, NodeKind};
use crate::core::filesystem::volumes::fat_deleted::{self as recover, FatGeom, FatTable};
use crate::core::filesystem::volumes::file_layout::FileLayouts;
use crate::core::filesystem::{deleted, image_runs};

const BOOT_SECTOR_LEN: usize = 512;
const BOOT_SIGNATURE: [u8; 2] = [0x55, 0xAA];
const FAT32_BACKUP_BOOT_SECTOR: u64 = 6;

#[derive(Debug, Clone, Copy)]
pub enum FatSource {
    Partition(u8),
}

/// Parse a `fat:part:{N}:{hex(path)}` ID. Returns the source plus the
/// decoded UTF-8 path (with a leading `/`, or empty for the volume root).
pub fn parse_fat_id(id: &str) -> Option<(FatSource, String)> {
    let mut parts = id.splitn(4, ':');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("fat"), Some("part"), Some(part_id), Some(hex_path)) => {
            let part_id = part_id.parse().ok()?;
            let path = if hex_path.is_empty() {
                String::new()
            } else {
                let bytes = hex::decode(hex_path).ok()?;
                String::from_utf8(bytes).ok()?
            };
            Some((FatSource::Partition(part_id), path))
        }
        _ => None,
    }
}

pub fn open_fat_source(image: &Arc<DiskImage>, source: FatSource) -> Result<FatVolume> {
    match source {
        FatSource::Partition(part_id) => {
            let partition = find_partition(image, &part_id.to_string())?;
            FatVolume::open(Arc::clone(image), partition)
        }
    }
}

pub struct FatVolume {
    image: Arc<DiskImage>,
    partition_id: u8,
    base_offset: u64,
    length_bytes: u64,
    boot_sector_override: Option<[u8; BOOT_SECTOR_LEN]>,
    /// See [`Self::allocation()`].
    allocation: OnceLock<Traced<(FatGeom, FatTable)>>,
    layouts: Mutex<FileLayouts<FatFileMetadata>>,
}

impl FatVolume {
    pub fn open(image: Arc<DiskImage>, partition: &Partition) -> Result<Self> {
        let sector_size = image.sector_size as u64;
        let base_offset = partition
            .start_lba
            .checked_mul(sector_size)
            .ok_or_else(|| anyhow!(Failure::corrupt("FAT partition offset overflow")))?;
        let length_bytes = partition
            .length_lba
            .checked_mul(sector_size)
            .ok_or_else(|| anyhow!(Failure::corrupt("FAT partition length overflow")))?;
        let boot_sector_override =
            find_fat32_recovered_boot_sector(&image, base_offset, length_bytes, sector_size)?;
        let boot = match &boot_sector_override {
            Some(boot) => boot.to_vec(),
            None => image.read_range(base_offset, 512)?,
        };
        if !is_valid_fat_boot_sector(&boot, length_bytes) {
            anyhow::bail!(Failure::corrupt(
                "FAT invalid boot sector or volume outside partition"
            ));
        }
        let volume = Self {
            image,
            partition_id: partition.id,
            base_offset,
            length_bytes,
            boot_sector_override,
            allocation: OnceLock::new(),
            layouts: Mutex::default(),
        };
        // Eager-validate the boot sector so the caller sees parse errors at
        // open time instead of only when listing the root.
        volume.with_fs(|_| Ok(()))?;
        Ok(volume)
    }

    /// Lists the children of a path inside the volume. The path uses Unix-
    /// style separators with a leading `/` (or the empty string for root).
    pub fn children(&self, path: &str) -> Result<Vec<FsNode>> {
        let parent_id = self.node_id(path);
        let parent_path = path.to_string();
        self.with_fs(|fs| {
            let dir = if path.is_empty() || path == "/" {
                fs.root_dir()
            } else {
                let rel = path.trim_start_matches('/');
                fs.root_dir()
                    .open_dir(rel)
                    .map_err(|err| anyhow!("FAT open_dir {path}: {err}"))?
            };

            let mut out = Vec::new();
            for entry in dir.iter() {
                let entry = entry.map_err(|err| anyhow!("FAT dir entry under {path}: {err}"))?;
                let name = entry.file_name();
                if name == "." || name == ".." || name.is_empty() {
                    continue;
                }
                if entry
                    .attributes()
                    .contains(fatfs::FileAttributes::VOLUME_ID)
                {
                    continue;
                }
                let child_path = join_path(&parent_path, &name);
                let kind = if entry.is_dir() {
                    NodeKind::Dir
                } else {
                    NodeKind::File
                };
                let size = if entry.is_dir() { 0 } else { entry.len() };
                out.push(FsNode {
                    id: self.node_id(&child_path),
                    name,
                    parent_id: Some(parent_id.clone()),
                    kind,
                    size,
                    deleted: false,
                    inode: Some(self.base_offset + entry.entry_offset()),
                    timestamps: entry_timestamps(&entry),
                    link_target: None,
                    has_snapshot: false,
                });
            }
            out.sort_by(|a, b| {
                let ak = u8::from(a.kind != NodeKind::Dir);
                let bk = u8::from(b.kind != NodeKind::Dir);
                ak.cmp(&bk)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            Ok(out)
        })
    }

    pub fn root_children(&self) -> Result<Vec<FsNode>> {
        self.children("")
    }

    /// Lists `path`'s children including recovered deleted entries (P1-1). Live
    /// entries come from the vendored crate; deleted `0xE5` slots are decoded
    /// from the directory's raw clusters via [`crate::core::filesystem::volumes::fat_deleted`]
    /// and merged with `deleted: true`, retaining distinct same-name records.
    pub fn children_with_deleted(&self, path: &str) -> Result<Vec<FsNode>> {
        match self.children_with_deleted_strict(path) {
            Ok(nodes) => Ok(nodes),
            Err(error) => {
                tracing::debug!("fat deleted listing failed: {error:#}");
                self.children(path)
            }
        }
    }

    /// Recovery scans must report missing deletion metadata instead of silently
    /// returning only live entries. Ordinary browsing retains its tolerant fallback.
    pub(crate) fn children_with_deleted_strict(&self, path: &str) -> Result<Vec<FsNode>> {
        let mut out = self.children(path)?;
        let (geom, fat) = self.allocation()?;
        let cluster = recover::resolve_dir_cluster(&self.image, geom, fat, path)?;
        let directory = recover::read_dir_bytes(&self.image, geom, fat, cluster)?;
        let parent_id = self.node_id(path);
        let mut recovered = recover::scan_dir_deleted(&directory.bytes, geom);
        recover::reassemble(
            &mut recovered,
            geom,
            fat,
            cluster,
            |runs, offset, buffer| image_runs::read_into(&self.image, runs, offset, buffer),
        );
        for entry in recovered {
            let offset = directory.entry_offset(entry.slot_offset)?;
            out.push(self.recovered_node(&parent_id, entry, offset));
        }
        Ok(out)
    }

    /// The geometry and the allocation table, read for the first directory that
    /// is listed with its deleted entries.
    fn allocation(&self) -> Result<&(FatGeom, FatTable)> {
        if let Some(allocation) = self.allocation.get() {
            return Ok(allocation.get());
        }
        let allocation = Traced::read(|| {
            let geom = recover::open_geom(&self.image, self.base_offset)?;
            let fat = FatTable::load(&self.image, &geom)?;
            Ok((geom, fat))
        })?;
        Ok(self.allocation.get_or_init(|| allocation).get())
    }

    /// Build an `FsNode` for a recovered deleted FAT entry. Its id carries the
    /// image ranges of the content, so reads need neither the volume nor a
    /// cache; directories and files without located content are not readable.
    fn recovered_node(
        &self,
        parent_id: &str,
        entry: recover::RecoveredEntry,
        entry_offset: u64,
    ) -> FsNode {
        let runs = if entry.is_directory {
            &[]
        } else {
            entry.runs.as_slice()
        };
        FsNode {
            id: deleted::record_id(
                "fat",
                self.partition_id,
                parent_id,
                entry.slot_offset,
                entry.size,
                runs,
            ),
            name: entry.name,
            parent_id: Some(parent_id.to_string()),
            kind: if entry.is_directory {
                NodeKind::Dir
            } else {
                NodeKind::File
            },
            size: entry.size,
            deleted: true,
            inode: Some(entry_offset),
            timestamps: entry.timestamps,
            link_target: None,
            has_snapshot: false,
        }
    }

    pub fn partition_id(&self) -> u8 {
        self.partition_id
    }

    pub fn base_offset(&self) -> u64 {
        self.base_offset
    }

    /// Unallocated bytes in this volume, from the FAT's free-cluster count
    /// (`free_clusters × cluster_size`). `fatfs::stats()` walks the FAT once to
    /// count free clusters — exact, and cheap relative to a whole-volume scan.
    pub fn free_bytes(&self) -> Result<u64> {
        self.with_fs(|fs| {
            let stats = fs
                .stats()
                .map_err(|err| anyhow!("FAT stats part:{}: {err}", self.partition_id))?;
            Ok(stats.free_clusters() as u64 * stats.cluster_size() as u64)
        })
    }

    fn node_id(&self, path: &str) -> String {
        if path.is_empty() {
            format!("part:{}", self.partition_id)
        } else {
            format!(
                "fat:part:{}:{}",
                self.partition_id,
                hex::encode(path.as_bytes())
            )
        }
    }

    /// Constructs a fresh `fatfs::FileSystem` over the partition slice and
    /// hands it to the closure. The filesystem is dropped immediately after
    /// the closure returns; since our `Write` impl is a no-op (forensic
    /// read-only access) the library's drop-time `unmount_internal` cannot
    /// mutate the underlying image.
    fn with_fs<R>(
        &self,
        op: impl FnOnce(&fatfs::FileSystem<StdIoWrapper<PartitionCursor>>) -> Result<R>,
    ) -> Result<R> {
        let cursor = PartitionCursor {
            image: Arc::clone(&self.image),
            base_offset: self.base_offset,
            length_bytes: self.length_bytes,
            boot_sector_override: self.boot_sector_override,
            position: 0,
            sector: Vec::new(),
            sector_offset: None,
        };
        let fs = fatfs::FileSystem::new(cursor, FsOptions::new())
            .map_err(|err| anyhow!("FAT open: {err}"))?;
        op(&fs)
    }
}

fn entry_timestamps<IO, TP, OCC>(entry: &fatfs::DirEntry<'_, IO, TP, OCC>) -> Mactb
where
    IO: fatfs::ReadWriteSeek,
    OCC: fatfs::OemCpConverter,
{
    let created = (entry.creation_time_fraction() <= 199)
        .then(|| fat_datetime_to_rfc3339(entry.created()))
        .flatten();
    Mactb {
        modified: fat_datetime_to_rfc3339(entry.modified()),
        accessed: fat_date_to_rfc3339(entry.accessed()),
        created: created.clone(),
        mft_changed: None,
        birth: created,
    }
}

fn fat_datetime_to_rfc3339(dt: FatDateTime) -> Option<String> {
    let date = NaiveDate::from_ymd_opt(
        i32::from(dt.date.year),
        u32::from(dt.date.month),
        u32::from(dt.date.day),
    )?;
    let naive = date.and_hms_milli_opt(
        u32::from(dt.time.hour),
        u32::from(dt.time.min),
        u32::from(dt.time.sec),
        u32::from(dt.time.millis),
    )?;
    Some(naive.format("%Y-%m-%dT%H:%M:%S%.3f").to_string())
}

fn fat_date_to_rfc3339(date: FatDate) -> Option<String> {
    let naive = NaiveDate::from_ymd_opt(
        i32::from(date.year),
        u32::from(date.month),
        u32::from(date.day),
    )?
    .and_hms_opt(0, 0, 0)?;
    Some(naive.format("%Y-%m-%dT%H:%M:%S%.3f").to_string())
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() || parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_dir(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[..i]).unwrap_or("")
}

fn leaf_name(rel: &str) -> Result<&str> {
    let leaf = rel.rsplit('/').next().unwrap_or("");
    if leaf.is_empty() {
        anyhow::bail!("FAT path has no leaf: /{rel}");
    }
    Ok(leaf)
}

/// Cursor that exposes a partition slice of `DiskImage` as `std::io::Read +
/// Seek + Write`. `Write` is a no-op so any drop-time bookkeeping the FAT
/// library tries to flush silently disappears — our access is read-only by
/// contract, regardless of what the upstream code path believes it is doing.
struct PartitionCursor {
    image: Arc<DiskImage>,
    base_offset: u64,
    length_bytes: u64,
    boot_sector_override: Option<[u8; BOOT_SECTOR_LEN]>,
    position: u64,
    /// The sector read last: the library asks for metadata a few bytes at a
    /// time.
    sector: Vec<u8>,
    sector_offset: Option<u64>,
}

impl Read for PartitionCursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length_bytes || buf.is_empty() {
            return Ok(0);
        }
        let skip = self.position % BOOT_SECTOR_LEN as u64;
        let offset = self.position - skip;
        if self.sector_offset != Some(offset) {
            let length = (self.length_bytes - offset).min(BOOT_SECTOR_LEN as u64) as usize;
            self.sector = self
                .image
                .read_range(self.base_offset + offset, length)
                .map_err(|err| io::Error::other(err.to_string()))?;
            if let (0, Some(boot_sector)) = (offset, &self.boot_sector_override) {
                self.sector = boot_sector.to_vec();
            }
            self.sector_offset = Some(offset);
        }
        let bytes = self.sector.get(skip as usize..).unwrap_or_default();
        let copied = bytes.len().min(buf.len());
        buf[..copied].copy_from_slice(&bytes[..copied]);
        self.position += copied as u64;
        Ok(copied)
    }
}

impl Seek for PartitionCursor {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(offset) => offset as i128,
            SeekFrom::Current(delta) => self.position as i128 + delta as i128,
            SeekFrom::End(delta) => self.length_bytes as i128 + delta as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "FAT cursor seek before start",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

impl Write for PartitionCursor {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Forensic read-only: pretend the write succeeded so the library's
        // drop-time bookkeeping (dirty flag clear, FS Info flush) cannot
        // touch the underlying image. The image bytes are produced from
        // `read_range`, which returns owned copies, so no aliasing risk.
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn find_fat32_recovered_boot_sector(
    image: &DiskImage,
    base_offset: u64,
    length_bytes: u64,
    sector_size: u64,
) -> Result<Option<[u8; BOOT_SECTOR_LEN]>> {
    if length_bytes < (FAT32_BACKUP_BOOT_SECTOR + 1) * sector_size {
        return Ok(None);
    }

    let primary = image.read_range(base_offset, BOOT_SECTOR_LEN)?;
    if is_valid_fat_boot_sector(&primary, length_bytes) {
        return Ok(None);
    }

    if read_u16(&primary, 22).is_some_and(|size| size != 0) {
        return Ok(None);
    }
    let logical_sector = read_u16(&primary, 11)
        .filter(|size| matches!(size, 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768))
        .map(u64::from)
        .unwrap_or(sector_size);
    let backup_sector = read_u16(&primary, 50)
        .filter(|sector| *sector > 0 && *sector != u16::MAX)
        .map(u64::from)
        .unwrap_or(FAT32_BACKUP_BOOT_SECTOR);
    if (backup_sector + 1) * logical_sector > length_bytes {
        return Ok(None);
    }
    let backup_offset = base_offset + backup_sector * logical_sector;
    let backup = image.read_range(backup_offset, BOOT_SECTOR_LEN)?;
    if !is_valid_fat_boot_sector(&backup, length_bytes) {
        let slice = PartitionSlice::new(image, base_offset, length_bytes);
        return recover_fat32_boot_sector(&slice, length_bytes, sector_size);
    }

    let mut boot_sector = [0u8; BOOT_SECTOR_LEN];
    boot_sector.copy_from_slice(&backup);
    Ok(Some(boot_sector))
}

fn is_valid_fat_boot_sector(bytes: &[u8], volume_size: u64) -> bool {
    if bytes.len() < BOOT_SECTOR_LEN || bytes[510..512] != BOOT_SIGNATURE {
        return false;
    }
    let Some(bytes_per_sector) = read_u16(bytes, 11) else {
        return false;
    };
    if !matches!(
        bytes_per_sector,
        512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768
    ) {
        return false;
    }
    let sectors_per_cluster = bytes[13];
    if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
        return false;
    }
    let Some(total_sectors_16) = read_u16(bytes, 19) else {
        return false;
    };
    let Some(total_sectors_32) = read_u32(bytes, 32) else {
        return false;
    };
    let total_sectors = if total_sectors_16 != 0 {
        u32::from(total_sectors_16)
    } else {
        total_sectors_32
    };
    if total_sectors == 0 {
        return false;
    }
    let declared_bytes = u64::from(total_sectors).saturating_mul(u64::from(bytes_per_sector));
    declared_bytes <= volume_size && FatGeom::parse(bytes, 0).is_ok()
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}
