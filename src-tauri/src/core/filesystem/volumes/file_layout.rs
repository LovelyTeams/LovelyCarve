//! Reading the files of FAT and exFAT volumes from where they lie in the image.
//!
//! Finding that out follows the whole cluster chain of a file, so a volume keeps
//! it for the next range of the same file.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{bail, Result};
use parking_lot::Mutex;

use crate::core::evidence::image::{DiskImage, Traced};
use crate::core::filesystem::fs_dispatch::build_stat;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, FsStat};
use crate::core::filesystem::{image_runs, range_read};

/// Limits of the layouts a volume keeps. A disk image cut to fit FAT32 is
/// hundreds of files that are read in turn.
pub(super) const MAX_LAYOUTS: usize = 1024;
const MAX_LAYOUT_RUNS: usize = 1 << 16;

/// A regular file and where its content lies in the image.
pub(super) struct FileLayout<M> {
    pub(super) metadata: M,
    pub(super) entry_offset: u64,
    pub(super) size: u64,
    /// The content reads as zero from here on.
    pub(super) initialized: u64,
    pub(super) runs: Vec<FsDataRun>,
}

impl<M> FileLayout<M> {
    /// Fills `buffer` from logical `offset` and returns the bytes read, fewer
    /// than `buffer.len()` only at the end of the file.
    pub(super) fn read_into(
        &self,
        image: &DiskImage,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize> {
        let length = self.size.saturating_sub(offset).min(buffer.len() as u64) as usize;
        let stored = self.initialized.saturating_sub(offset).min(length as u64) as usize;
        let read = image_runs::read_into(image, &self.runs, offset, &mut buffer[..stored])?;
        if read != stored {
            bail!("file data short read: {read}/{stored} bytes");
        }
        buffer[stored..length].fill(0);
        Ok(length)
    }

    pub(super) fn read_range(
        &self,
        image: &DiskImage,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        let mut read_at = |offset: u64, buffer: &mut [u8]| self.read_into(image, offset, buffer);
        range_read::read_range(&mut read_at, self.size, offset, length)
    }

    pub(super) fn stream(
        &self,
        image: &DiskImage,
        chunk_size: usize,
        mut visitor: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<u64> {
        let mut read_at = |offset: u64, buffer: &mut [u8]| self.read_into(image, offset, buffer);
        let chunk_size = chunk_size.max(64 * 1024);
        range_read::stream(&mut read_at, 0, self.size, chunk_size, &mut visitor)
    }

    pub(super) fn stat(&self, image: &DiskImage, node_id: &str) -> Result<FsStat> {
        let sample = self.read_range(image, 0, 4096)?;
        Ok(build_stat(
            node_id,
            self.size,
            Some(self.entry_offset),
            None,
            &sample,
            self.runs.clone(),
        ))
    }
}

/// The layouts of the files read so far, by path.
pub(super) struct FileLayouts<M> {
    pub(super) files: HashMap<String, Traced<Arc<FileLayout<M>>>>,
    runs: usize,
}

impl<M> Default for FileLayouts<M> {
    fn default() -> Self {
        Self {
            files: HashMap::new(),
            runs: 0,
        }
    }
}

impl<M> FileLayouts<M> {
    /// The layout of the file at `path`, which `read` looks up the first time.
    pub(super) fn get_or_read(
        layouts: &Mutex<Self>,
        path: &str,
        read: impl FnOnce() -> Result<FileLayout<M>>,
    ) -> Result<Arc<FileLayout<M>>> {
        if let Some(layout) = layouts.lock().files.get(path) {
            return Ok(Arc::clone(layout.get()));
        }
        let traced = Traced::read(|| read().map(Arc::new))?;
        let layout = Arc::clone(traced.get());
        let runs = layout.runs.len();
        let mut layouts = layouts.lock();
        if layouts.files.len() == MAX_LAYOUTS || layouts.runs + runs > MAX_LAYOUT_RUNS {
            *layouts = Self::default();
        }
        layouts.runs += runs;
        layouts.files.insert(path.to_string(), traced);
        Ok(layout)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;

    use super::*;
    use crate::core::filesystem::evidence_session::EvidenceSession;
    use crate::core::filesystem::tree::fs_tree::FsSession;

    /// Asserts that a session returns `expected` for the first file in the root
    /// of the volume at `path`, whichever way it reads the file.
    pub(in super::super) fn assert_session_reads(path: &Path, expected: &[u8]) {
        let image = Arc::new(EvidenceSession::open(path).unwrap());
        let mut session = FsSession::new(&image);
        let root = session.children("part:0").unwrap();
        range_read::assert_reads_alike(&mut session, &root[0].id, expected);
    }
}
