//! exFAT file access: the entry of a file and its clusters in the FAT say where
//! the content lies in the image.

use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use exfat::Item;

use super::{path_segments, timestamps_to_mactb, ExfatVolume};
use crate::core::common::error::Failure;
use crate::core::filesystem::fs_dispatch::RangeRead;
use crate::core::filesystem::image_runs;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, FsStat, Mactb};
use crate::core::filesystem::volumes::file_layout::{FileLayout, FileLayouts};

/// Native exFAT metadata; uninitialized bytes through `size` read as zero.
#[derive(Debug, Clone)]
pub struct ExfatFileMetadata {
    pub entry_offset: u64,
    pub name: String,
    pub attributes: u16,
    pub size: u64,
    pub valid_data_length: u64,
    pub timestamps: Mactb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExfatVolumeMetadata {
    pub label: Option<String>,
    pub serial_number: u32,
    pub cluster_size: u64,
}

impl ExfatVolume {
    pub fn volume_metadata(&self) -> Result<ExfatVolumeMetadata> {
        let boot = self.boot_sector;
        Ok(ExfatVolumeMetadata {
            label: self.root.get().volume_label().map(str::to_string),
            serial_number: u32::from_le_bytes(boot[100..104].try_into()?),
            cluster_size: 1u64 << (boot[108] + boot[109]),
        })
    }

    pub fn file_metadata(&self, path: &str) -> Result<ExfatFileMetadata> {
        self.file_layout(path).map(|layout| layout.metadata.clone())
    }

    pub fn live_data_runs(&self, path: &str) -> Result<Vec<FsDataRun>> {
        self.file_layout(path).map(|layout| layout.runs.clone())
    }

    fn file_layout(&self, path: &str) -> Result<Arc<FileLayout<ExfatFileMetadata>>> {
        FileLayouts::get_or_read(&self.layouts, path, || self.read_file_layout(path))
    }

    fn read_file_layout(&self, path: &str) -> Result<FileLayout<ExfatFileMetadata>> {
        let segments = path_segments(path);
        let (name, directory) = segments
            .split_last()
            .ok_or_else(|| anyhow!("exFAT path has no leaf: {path}"))?;
        self.with_directory(directory, |items, _| {
            let mut files = items.iter().filter_map(|item| match item {
                Item::File(file) => Some(file),
                Item::Directory(_) => None,
            });
            // A damaged directory can hold names that differ in case only.
            let file = files
                .clone()
                .find(|file| file.name() == *name)
                .or_else(|| files.find(|file| file.name().eq_ignore_ascii_case(name)))
                .ok_or_else(|| {
                    anyhow!(Failure::not_found(format!("exFAT file not found: {path}")))
                })?;
            let runs = self.runs(file.extents())?;
            if image_runs::total_length(&runs) != file.len() {
                bail!("exFAT incomplete allocation map");
            }
            let metadata = ExfatFileMetadata {
                entry_offset: self
                    .base_offset
                    .checked_add(file.entry_offset())
                    .ok_or_else(|| anyhow!(Failure::corrupt("exFAT offset overflow")))?,
                name: file.name().to_string(),
                attributes: file.attributes().bits(),
                size: file.len(),
                valid_data_length: file.valid_data_length(),
                timestamps: timestamps_to_mactb(file.timestamps()),
            };
            Ok(FileLayout {
                entry_offset: metadata.entry_offset,
                size: metadata.size,
                initialized: metadata.valid_data_length,
                metadata,
                runs,
            })
        })
    }

    /// The image ranges of `extents`, clusters given as partition offset and
    /// length.
    pub(super) fn runs(
        &self,
        extents: impl IntoIterator<Item = (u64, u64)>,
    ) -> Result<Vec<FsDataRun>> {
        let mut runs: Vec<FsDataRun> = Vec::new();
        let mut logical_offset = 0;
        for (offset, length) in extents {
            if offset
                .checked_add(length)
                .is_none_or(|end| end > self.length_bytes)
            {
                bail!("exFAT extent outside partition");
            }
            let physical_offset = self
                .base_offset
                .checked_add(offset)
                .ok_or_else(|| anyhow!(Failure::corrupt("exFAT extent offset overflow")))?;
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
        Ok(runs)
    }

    pub fn read_file(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        self.read_file_range(path, 0, max_bytes)
    }

    /// Reads only the requested physical extents; offset beyond EOF returns empty.
    pub fn read_file_range(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        self.file_layout(path)?
            .read_range(&self.image, offset, length)
    }

    /// Runs `run` with a positioned reader over the file at `path`.
    pub fn with_range_reader(
        &self,
        path: &str,
        run: &mut dyn FnMut(RangeRead<'_>) -> Result<()>,
    ) -> Result<()> {
        let layout = self.file_layout(path)?;
        run(&mut |offset, buffer| layout.read_into(&self.image, offset, buffer))
    }

    pub fn stream_file<F>(&self, path: &str, chunk_size: usize, visitor: F) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        self.file_layout(path)?
            .stream(&self.image, chunk_size, visitor)
    }

    pub fn file_stat(&self, path: &str, node_id: &str) -> Result<FsStat> {
        self.file_layout(path)?.stat(&self.image, node_id)
    }
}
