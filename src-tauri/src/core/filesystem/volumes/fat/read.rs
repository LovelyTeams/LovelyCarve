//! Validated FAT file layouts shared by full, ranged, streamed and stat reads.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};

use super::{entry_timestamps, leaf_name, parent_dir, FatVolume};
use crate::core::common::error::Failure;
use crate::core::evidence::image::Traced;
use crate::core::filesystem::fs_dispatch::{build_stat, RangeRead};
use crate::core::filesystem::image_runs;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, FsStat, Mactb};

/// Limits of the layouts a volume keeps. A disk image cut to fit FAT32 is
/// hundreds of files that are read in turn.
pub(super) const MAX_LAYOUTS: usize = 1024;
const MAX_LAYOUT_RUNS: usize = 1 << 16;

/// A regular file and where its content lies in the image.
pub(super) struct FileLayout {
    metadata: FatFileMetadata,
    runs: Vec<FsDataRun>,
}

/// The layouts of the files read so far, by path.
#[derive(Default)]
pub(super) struct Layouts {
    pub(super) files: HashMap<String, Traced<Arc<FileLayout>>>,
    runs: usize,
}

/// Source FAT metadata; attributes are FAT flags, not POSIX mode bits.
#[derive(Debug, Clone)]
pub struct FatFileMetadata {
    pub entry_offset: u64,
    pub name: String,
    pub short_name: String,
    pub attributes: u8,
    pub size: u64,
    pub timestamps: Mactb,
}

/// Volume identity as recorded by the BPB and root label entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FatVolumeMetadata {
    pub format: String,
    pub label: String,
    pub serial_number: u32,
    pub cluster_size: u32,
}

impl FatVolume {
    pub fn volume_metadata(&self) -> Result<FatVolumeMetadata> {
        self.with_fs(|fs| {
            let label = fs
                .read_volume_label_from_root_dir()
                .map_err(|error| anyhow!("FAT volume label: {error}"))?
                .unwrap_or_else(|| fs.volume_label());
            Ok(FatVolumeMetadata {
                format: match fs.fat_type() {
                    fatfs::FatType::Fat12 => "FAT12",
                    fatfs::FatType::Fat16 => "FAT16",
                    fatfs::FatType::Fat32 => "FAT32",
                }
                .to_string(),
                label,
                serial_number: fs.volume_id(),
                cluster_size: fs.cluster_size(),
            })
        })
    }

    pub fn file_metadata(&self, path: &str) -> Result<FatFileMetadata> {
        self.file_layout(path).map(|layout| layout.metadata.clone())
    }

    /// The layout of the file at `path`. Reading it follows the whole cluster
    /// chain, so it is kept for the next range of the file.
    fn file_layout(&self, path: &str) -> Result<Arc<FileLayout>> {
        if let Some(layout) = self.layouts.lock().files.get(path) {
            return Ok(Arc::clone(layout.get()));
        }
        let traced = Traced::read(|| self.read_file_layout(path).map(Arc::new))?;
        let layout = Arc::clone(traced.get());
        let runs = layout.runs.len();
        let mut layouts = self.layouts.lock();
        if layouts.files.len() == MAX_LAYOUTS || layouts.runs + runs > MAX_LAYOUT_RUNS {
            *layouts = Layouts::default();
        }
        layouts.runs += runs;
        layouts.files.insert(path.to_string(), traced);
        Ok(layout)
    }

    fn read_file_layout(&self, path: &str) -> Result<FileLayout> {
        let relative = path.trim_start_matches('/');
        let leaf = leaf_name(relative)?;
        let parent = parent_dir(relative);
        self.with_fs(|fs| {
            let directory = if parent.is_empty() {
                fs.root_dir()
            } else {
                fs.root_dir()
                    .open_dir(parent)
                    .map_err(|error| anyhow!("FAT directory {path}: {error}"))?
            };
            for entry in directory.iter() {
                let entry = entry.map_err(|error| anyhow!("FAT entry {path}: {error}"))?;
                if !entry.eq_name(leaf) {
                    continue;
                }
                let metadata = FatFileMetadata {
                    entry_offset: self
                        .base_offset
                        .checked_add(entry.entry_offset())
                        .ok_or_else(|| anyhow!(Failure::corrupt("FAT entry offset overflow")))?,
                    name: entry.file_name(),
                    short_name: entry.short_file_name(),
                    attributes: entry.attributes().bits(),
                    size: entry.len(),
                    timestamps: entry_timestamps(&entry),
                };
                if entry.is_dir()
                    || entry
                        .attributes()
                        .contains(fatfs::FileAttributes::VOLUME_ID)
                {
                    bail!("FAT entry {path} is not a regular file");
                }
                let mut file = entry.to_file();
                let mut runs: Vec<FsDataRun> = Vec::new();
                let mut visited = HashSet::new();
                let mut logical_offset = 0;
                for extent in file.extents() {
                    let extent = extent.map_err(|error| anyhow!("FAT extents {path}: {error}"))?;
                    let length = u64::from(extent.size);
                    if length == 0 || !visited.insert(extent.offset) {
                        bail!(Failure::corrupt(format!(
                            "FAT invalid or cyclic cluster chain: {path}"
                        )));
                    }
                    if extent
                        .offset
                        .checked_add(length)
                        .is_none_or(|end| end > self.length_bytes)
                    {
                        bail!("FAT extent outside partition: {path}");
                    }
                    let physical_offset =
                        self.base_offset.checked_add(extent.offset).ok_or_else(|| {
                            anyhow!(Failure::corrupt(format!(
                                "FAT extent offset overflow: {path}"
                            )))
                        })?;
                    if let Some(previous) = runs
                        .last_mut()
                        .filter(|run| run.physical_offset + run.length == physical_offset)
                    {
                        previous.length += length;
                    } else {
                        runs.push(FsDataRun {
                            logical_offset,
                            physical_offset,
                            length,
                        });
                    }
                    logical_offset += length;
                }
                if logical_offset != metadata.size {
                    bail!(Failure::corrupt(format!(
                        "FAT truncated cluster chain {path}: {logical_offset}/{} bytes",
                        metadata.size
                    )));
                }
                return Ok(FileLayout { metadata, runs });
            }
            bail!(Failure::not_found(format!("FAT file not found: {path}")))
        })
    }

    /// Fills `buffer` from logical `offset` and returns the bytes read, fewer
    /// than `buffer.len()` only at the end of the file.
    fn read_into(&self, layout: &FileLayout, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        let want = layout
            .metadata
            .size
            .saturating_sub(offset)
            .min(buffer.len() as u64) as usize;
        let read = image_runs::read_into(&self.image, &layout.runs, offset, &mut buffer[..want])?;
        if read != want {
            bail!("FAT data short read: {read}/{want} bytes");
        }
        Ok(read)
    }

    fn read_range(&self, layout: &FileLayout, offset: u64, length: usize) -> Result<Vec<u8>> {
        let available = layout.metadata.size.saturating_sub(offset);
        let mut bytes = vec![0; available.min(length as u64) as usize];
        self.read_into(layout, offset, &mut bytes)?;
        Ok(bytes)
    }

    pub fn read_file(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        self.read_file_range(path, 0, max_bytes)
    }

    /// Reads only the requested physical extents; offset beyond EOF returns empty.
    pub fn read_file_range(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        let layout = self.file_layout(path)?;
        self.read_range(&layout, offset, length)
    }

    /// Runs `run` with a positioned reader over the file at `path`.
    pub fn with_range_reader(
        &self,
        path: &str,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<()> {
        let layout = self.file_layout(path)?;
        run(&mut |offset, buffer| self.read_into(&layout, offset, buffer))
    }

    pub fn stream_file<F>(&self, path: &str, chunk_size: usize, mut visitor: F) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let layout = self.file_layout(path)?;
        let size = layout.metadata.size;
        let mut buffer = vec![0; chunk_size.max(64 * 1024).min(size as usize)];
        let mut offset = 0;
        while offset < size {
            let read = self.read_into(&layout, offset, &mut buffer)?;
            visitor(&buffer[..read])?;
            offset += read as u64;
        }
        Ok(size)
    }

    pub fn data_runs(&self, path: &str) -> Result<Vec<FsDataRun>> {
        if path.is_empty() {
            return Ok(Vec::new());
        }
        self.file_layout(path).map(|layout| layout.runs.clone())
    }

    pub fn file_stat(&self, path: &str, node_id: &str) -> Result<FsStat> {
        let layout = self.file_layout(path)?;
        let sample = self.read_range(&layout, 0, 4096)?;
        Ok(build_stat(
            node_id,
            layout.metadata.size,
            Some(layout.metadata.entry_offset),
            None,
            &sample,
            layout.runs.clone(),
        ))
    }
}
