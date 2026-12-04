//! Read-only exFAT volume adapter built on the vendored `exfat` crate.
//!
//! Opening a volume reads its FAT and its root directory, which serve every
//! listing and read from then on: an
//! [`crate::core::filesystem::tree::fs_tree::FsSession`] keeps the volume and so
//! reads the FAT once. All access is `&self`.
//!
//! Node IDs encode the absolute UTF-8 path inside the volume as hex bytes:
//! `exfat:part:{N}:{hex(/path/to/entry)}`. The empty-hex form denotes the
//! volume root and is never emitted directly — the partition node itself
//! stands in for the root.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use chrono::{Duration, NaiveDate, TimeZone, Utc};
use parking_lot::Mutex;

mod read;
pub use read::{ExfatFileMetadata, ExfatVolumeMetadata};
#[cfg(test)]
mod fixture_tests;
#[cfg(test)]
pub(crate) mod test_support;
use exfat::timestamp::{Timestamp as ExfatTimestamp, Timestamps as ExfatTimestamps};
use exfat::{Item, Root};

use crate::core::common::error::Failure;
use crate::core::evidence::image::find_partition;
use crate::core::evidence::image::{DiskImage, Partition, Traced};
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb, NodeKind};
use crate::core::filesystem::volumes::exfat_recover as recover;
use crate::core::filesystem::volumes::file_layout::FileLayouts;
use crate::core::filesystem::{deleted, image_runs};

/// Most bytes of a directory that are scanned for deleted entries, the largest
/// size exFAT allows.
const MAX_DIRECTORY_BYTES: u64 = 256 << 20;

#[derive(Debug, Clone, Copy)]
pub enum ExfatSource {
    Partition(u8),
}

/// Parse an `exfat:part:{N}:{hex(path)}` ID. Returns the source plus the
/// decoded UTF-8 path (with a leading `/`, or empty for the volume root).
pub fn parse_exfat_id(id: &str) -> Option<(ExfatSource, String)> {
    let mut parts = id.splitn(4, ':');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("exfat"), Some("part"), Some(part_id), Some(hex_path)) => {
            let part_id = part_id.parse().ok()?;
            let path = if hex_path.is_empty() {
                String::new()
            } else {
                let bytes = hex::decode(hex_path).ok()?;
                String::from_utf8(bytes).ok()?
            };
            Some((ExfatSource::Partition(part_id), path))
        }
        _ => None,
    }
}

pub fn open_exfat_source(image: &Arc<DiskImage>, source: ExfatSource) -> Result<ExfatVolume> {
    match source {
        ExfatSource::Partition(part_id) => {
            let partition = find_partition(image, &part_id.to_string())?;
            ExfatVolume::open(Arc::clone(image), partition)
        }
    }
}

pub struct ExfatVolume {
    image: Arc<DiskImage>,
    partition_id: u8,
    base_offset: u64,
    length_bytes: u64,
    boot_sector: [u8; 512],
    /// The FAT and the root directory.
    root: Traced<Root<PartitionPart>>,
    /// The directories from the root down to the one used last, by name.
    open_directories: Mutex<Vec<(String, Traced<OpenDirectory>)>>,
    layouts: Mutex<FileLayouts<ExfatFileMetadata>>,
}

/// A directory below the root: its items and the clusters that hold them, as
/// partition offset and length.
struct OpenDirectory {
    items: Vec<Item<PartitionPart>>,
    extents: Vec<(u64, u64)>,
}

impl ExfatVolume {
    pub fn open(image: Arc<DiskImage>, partition: &Partition) -> Result<Self> {
        let sector_size = image.sector_size as u64;
        let base_offset = partition
            .start_lba
            .checked_mul(sector_size)
            .ok_or_else(|| anyhow!(Failure::corrupt("exFAT partition offset overflow")))?;
        let length_bytes = partition
            .length_lba
            .checked_mul(sector_size)
            .ok_or_else(|| anyhow!(Failure::corrupt("exFAT partition length overflow")))?;
        base_offset
            .checked_add(length_bytes)
            .ok_or_else(|| anyhow!(Failure::corrupt("exFAT partition end overflow")))?;
        let boot = recover::read_effective_boot_sector(&image, base_offset)?;
        if !(9..=12).contains(&boot[108]) {
            anyhow::bail!(Failure::corrupt("exFAT invalid boot sector"));
        }
        let declared_sectors = u64::from_le_bytes(boot[72..80].try_into()?);
        if declared_sectors
            .checked_mul(1u64 << boot[108])
            .is_none_or(|size| size > length_bytes)
        {
            anyhow::bail!("exFAT declared volume extends outside partition");
        }
        let part = PartitionPart {
            image: Arc::clone(&image),
            base_offset,
            length_bytes,
            boot_sector: boot,
        };
        let root = Traced::read(|| Root::open(part).map_err(|err| anyhow!("exFAT open: {err:?}")))?;
        Ok(Self {
            image,
            partition_id: partition.id,
            base_offset,
            length_bytes,
            boot_sector: boot,
            root,
            open_directories: Mutex::default(),
            layouts: Mutex::default(),
        })
    }

    pub fn root_children(&self) -> Result<Vec<FsNode>> {
        self.children("")
    }

    /// Lists `path`'s children including recovered deleted entry sets (P1-1).
    /// Live entries come from the vendored crate; deleted sets (type byte high
    /// bit cleared) are decoded from the directory's raw clusters via
    /// [`crate::core::filesystem::volumes::exfat_recover`] and merged with `deleted: true`.
    pub fn children_with_deleted(&self, path: &str) -> Result<Vec<FsNode>> {
        match self.children_with_deleted_strict(path) {
            Ok(nodes) => Ok(nodes),
            Err(error) => {
                tracing::debug!("exfat deleted listing failed: {error:#}");
                self.children(path)
            }
        }
    }

    /// Recovery scans must report missing deletion metadata instead of silently
    /// returning only live entries. Ordinary browsing retains its tolerant fallback.
    pub(crate) fn children_with_deleted_strict(&self, path: &str) -> Result<Vec<FsNode>> {
        Ok(self
            .recovery_children(path)?
            .into_iter()
            .map(|(node, _)| node)
            .collect())
    }

    /// Strict recovery listing with the initialized length of each deleted file.
    /// Live entries use their native logical reader and need no override.
    pub(crate) fn recovery_children(&self, path: &str) -> Result<Vec<(FsNode, Option<u64>)>> {
        let geom = recover::ExfatGeom::parse(&self.boot_sector, self.base_offset)?;
        let fat = self.root.get().fat();
        let parent_id = self.node_id(path);
        self.with_directory(&path_segments(path), |items, extents| {
            let mut out = self
                .nodes_from_items(path, items)?
                .into_iter()
                .map(|node| (node, None))
                .collect::<Vec<_>>();
            for entry in recover::scan_dir_deleted(&self.read_directory(extents)?) {
                let initialized = entry.valid_data_length;
                out.push((
                    recovered_node(self.partition_id, &parent_id, entry, &geom, fat),
                    Some(initialized),
                ));
            }
            Ok(out)
        })
    }

    /// Lists the direct children of `path` inside the volume. `path` uses
    /// Unix-style separators with a leading `/`, or is empty for the volume
    /// root.
    pub fn children(&self, path: &str) -> Result<Vec<FsNode>> {
        self.with_directory(&path_segments(path), |items, _| {
            self.nodes_from_items(path, items)
        })
    }

    /// Builds the sorted child `FsNode`s for `parent_path` from its items.
    fn nodes_from_items(
        &self,
        parent_path: &str,
        items: &[Item<PartitionPart>],
    ) -> Result<Vec<FsNode>> {
        let parent_id = self.node_id(parent_path);
        let mut out = Vec::new();
        for item in items {
            match item {
                Item::Directory(dir) => {
                    let name = dir.name().to_string();
                    if name.is_empty() || name == "." || name == ".." {
                        continue;
                    }
                    let child_path = join_path(parent_path, &name);
                    out.push(FsNode {
                        id: self.node_id(&child_path),
                        name,
                        parent_id: Some(parent_id.clone()),
                        kind: NodeKind::Dir,
                        size: 0,
                        deleted: false,
                        inode: Some(self.base_offset + dir.entry_offset()),
                        timestamps: timestamps_to_mactb(dir.timestamps()),
                        link_target: None,
                        has_snapshot: false,
                    });
                }
                Item::File(file) => {
                    let name = file.name().to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let child_path = join_path(parent_path, &name);
                    out.push(FsNode {
                        id: self.node_id(&child_path),
                        name,
                        parent_id: Some(parent_id.clone()),
                        kind: NodeKind::File,
                        size: file.len(),
                        deleted: false,
                        inode: Some(self.base_offset + file.entry_offset()),
                        timestamps: timestamps_to_mactb(file.timestamps()),
                        link_target: None,
                        has_snapshot: false,
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            let ak = u8::from(a.kind != NodeKind::Dir);
            let bk = u8::from(b.kind != NodeKind::Dir);
            ak.cmp(&bk)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    /// Runs `op` on the items of the directory named by `segments` and on the
    /// clusters that hold them. The directories on the way stay open, so reading
    /// the files of a directory lists it once.
    fn with_directory<R>(
        &self,
        segments: &[&str],
        op: impl FnOnce(&[Item<PartitionPart>], &[(u64, u64)]) -> Result<R>,
    ) -> Result<R> {
        let root = self.root.get();
        let mut open = std::mem::take(&mut *self.open_directories.lock());
        let kept = open
            .iter()
            .zip(segments)
            .take_while(|((name, _), segment)| name == *segment)
            .count();
        open.truncate(kept);
        for segment in &segments[kept..] {
            let directory = Traced::read(|| {
                let items = match open.last() {
                    Some((_, parent)) => &parent.get().items,
                    None => root.items(),
                };
                open_directory(items, segment)
            })?;
            open.push((segment.to_string(), directory));
        }
        let result = match open.last() {
            Some((_, directory)) => {
                let OpenDirectory { items, extents } = directory.get();
                op(items, extents)
            }
            None => op(root.items(), root.extents()),
        };
        *self.open_directories.lock() = open;
        result
    }

    /// The bytes of the directory in `extents`, deleted entries included.
    fn read_directory(&self, extents: &[(u64, u64)]) -> Result<Vec<u8>> {
        let runs = self.runs(extents.iter().copied())?;
        if image_runs::total_length(&runs) > MAX_DIRECTORY_BYTES {
            anyhow::bail!(Failure::resource_limit(
                "exFAT directory exceeds recovery limit"
            ));
        }
        let mut bytes = Vec::new();
        for run in runs {
            let length = run.length as usize;
            let read = self.image.read_range(run.physical_offset, length)?;
            if read.len() != length {
                anyhow::bail!("exFAT directory short read");
            }
            bytes.extend_from_slice(&read);
        }
        Ok(bytes)
    }

    fn node_id(&self, path: &str) -> String {
        if path.is_empty() {
            format!("part:{}", self.partition_id)
        } else {
            format!(
                "exfat:part:{}:{}",
                self.partition_id,
                hex::encode(path.as_bytes())
            )
        }
    }
}

fn open_directory(items: &[Item<PartitionPart>], name: &str) -> Result<OpenDirectory> {
    let directory = items
        .iter()
        .find_map(|item| match item {
            Item::Directory(directory) if directory.name() == name => Some(directory),
            _ => None,
        })
        .ok_or_else(|| {
            anyhow!(Failure::not_found(format!(
                "exFAT directory not found: {name}"
            )))
        })?;
    let open = || -> Result<_, exfat::DirectoryError> {
        Ok(OpenDirectory {
            items: directory.open()?,
            extents: directory.extents()?,
        })
    };
    open().map_err(|err| anyhow!("exFAT open dir {name}: {err}"))
}

fn path_segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|seg| !seg.is_empty()).collect()
}

/// Build an `FsNode` for a recovered deleted exFAT entry set. Its id carries
/// the image ranges of the content; directories and files whose cluster chain
/// is gone are not readable.
fn recovered_node(
    partition_id: u8,
    parent_id: &str,
    entry: recover::RecoveredEntry,
    geom: &recover::ExfatGeom,
    fat: &[u32],
) -> FsNode {
    let runs = if entry.is_directory {
        Vec::new()
    } else {
        recover::data_runs(
            geom,
            fat,
            entry.first_cluster,
            entry.size,
            entry.no_fat_chain,
        )
    };
    FsNode {
        id: deleted::record_id(
            "exfat",
            partition_id,
            parent_id,
            entry.slot_offset,
            entry.size,
            &runs,
        ),
        name: entry.name,
        parent_id: Some(parent_id.to_string()),
        kind: if entry.is_directory {
            NodeKind::Dir
        } else {
            NodeKind::File
        },
        size: if entry.is_directory { 0 } else { entry.size },
        deleted: true,
        inode: None,
        timestamps: entry.timestamps,
        link_target: None,
        has_snapshot: false,
    }
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() || parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

fn timestamps_to_mactb(ts: &ExfatTimestamps) -> Mactb {
    Mactb {
        modified: exfat_ts_to_rfc3339(ts.modified()),
        accessed: exfat_ts_to_rfc3339(ts.accessed()),
        created: exfat_ts_to_rfc3339(ts.created()),
        mft_changed: None,
        birth: exfat_ts_to_rfc3339(ts.created()),
    }
}

pub(super) fn exfat_ts_to_rfc3339(ts: &ExfatTimestamp) -> Option<String> {
    if !ts.is_valid() {
        return None;
    }
    let date = ts.date();
    let time = ts.time();
    let naive = NaiveDate::from_ymd_opt(
        i32::from(date.year),
        u32::from(date.month),
        u32::from(date.day),
    )?
    .and_hms_milli_opt(
        u32::from(time.hour),
        u32::from(time.minute),
        u32::from(time.second),
        u32::from(ts.milliseconds()),
    )?;
    match ts.offset() {
        Some(offset) => Some(
            (Utc.from_utc_datetime(&naive) - Duration::minutes(15 * i64::from(offset)))
                .to_rfc3339(),
        ),
        None => Some(naive.format("%Y-%m-%dT%H:%M:%S%.3f").to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{exfat_ts_to_rfc3339, ExfatTimestamp};

    fn encoded_timestamp(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> u32 {
        (u32::from(year - 1980) << 25)
            | (u32::from(month) << 21)
            | (u32::from(day) << 16)
            | (u32::from(hour) << 11)
            | (u32::from(minute) << 5)
            | u32::from(second / 2)
    }

    #[test]
    fn exfat_timestamp_applies_positive_utc_offset() {
        let timestamp = ExfatTimestamp::new(encoded_timestamp(2024, 1, 2, 3, 4, 6), 0, 32);

        assert_eq!(
            exfat_ts_to_rfc3339(&timestamp).as_deref(),
            Some("2024-01-01T19:04:06+00:00")
        );
    }
}

/// `DiskPartition` view onto a partition slice of the underlying `DiskImage`.
struct PartitionPart {
    image: Arc<DiskImage>,
    base_offset: u64,
    length_bytes: u64,
    boot_sector: [u8; 512],
}

impl exfat::DiskPartition for PartitionPart {
    type Err = std::io::Error;

    fn read(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.length_bytes || buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.length_bytes - offset;
        let want = (buf.len() as u64).min(remaining) as usize;
        let bytes = self
            .image
            .read_range(self.base_offset + offset, want)
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        let copied = bytes.len();
        buf[..copied].copy_from_slice(&bytes);
        if offset < 512 {
            let overlap = copied.min(512 - offset as usize);
            buf[..overlap]
                .copy_from_slice(&self.boot_sector[offset as usize..offset as usize + overlap]);
        }
        Ok(copied)
    }
}
