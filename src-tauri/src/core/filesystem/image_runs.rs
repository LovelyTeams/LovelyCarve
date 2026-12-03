//! Content that node ids address by byte ranges of the image.
//!
//! Unallocated space, disk gaps, filesystem system areas and deleted files
//! whose clusters are known carry their ranges in the id, so reading them needs
//! no filesystem. A deleted file can lie in several ranges; every function here
//! reads them as one logical file.

use anyhow::{anyhow, Result};

use crate::core::common::error::Failure;
use crate::core::evidence::image::DiskImage;
use crate::core::filesystem::deleted::parse_run_id;
use crate::core::filesystem::fs_dispatch::build_stat;
use crate::core::filesystem::tree::fs_tree::{FsDataRun, FsStat};
use crate::core::filesystem::unalloc::parse_virtual_unalloc_id;

/// Leading bytes the type and entropy of a file are taken from.
const STAT_SAMPLE: usize = 4096;

/// The ranges `node_id` addresses, in logical order, or `None` for a node whose
/// content its filesystem reads.
pub fn of_node(node_id: &str) -> Option<Vec<FsDataRun>> {
    match parse_virtual_unalloc_id(node_id) {
        Some((physical_offset, length)) => Some(vec![FsDataRun {
            logical_offset: 0,
            physical_offset,
            length,
        }]),
        None => parse_run_id(node_id),
    }
}

/// Logical length of the file in `runs`.
pub fn total_length(runs: &[FsDataRun]) -> u64 {
    runs.last()
        .map_or(0, |run| run.logical_offset.saturating_add(run.length))
}

/// Fills `buffer` from logical `offset` and returns the bytes read, fewer than
/// `buffer.len()` only at the end of the file or where the image ends early.
pub fn read_into(
    image: &DiskImage,
    runs: &[FsDataRun],
    offset: u64,
    buffer: &mut [u8],
) -> Result<usize> {
    let first = runs.partition_point(|run| run.logical_offset.saturating_add(run.length) <= offset);
    let mut filled = 0;
    for run in runs.iter().skip(first) {
        let skipped = (offset + filled as u64).saturating_sub(run.logical_offset);
        let start = run
            .physical_offset
            .checked_add(skipped)
            .ok_or_else(|| anyhow!(Failure::corrupt("image run offset overflow")))?;
        let take = usize::try_from(run.length - skipped)
            .unwrap_or(usize::MAX)
            .min(buffer.len() - filled);
        let read = image.read_into_direct(start, &mut buffer[filled..filled + take])?;
        filled += read;
        if read < take || filled == buffer.len() {
            break;
        }
    }
    Ok(filled)
}

/// [`read_into`] a new buffer of at most `max_bytes`.
pub fn read_range(
    image: &DiskImage,
    runs: &[FsDataRun],
    offset: u64,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    // Ids come from outside: never allocate more than the image can fill.
    let available = total_length(runs).saturating_sub(offset).min(image.len());
    let mut bytes = vec![
        0;
        usize::try_from(available)
            .unwrap_or(usize::MAX)
            .min(max_bytes)
    ];
    let filled = read_into(image, runs, offset, &mut bytes)?;
    bytes.truncate(filled);
    Ok(bytes)
}

/// Hands the whole file to `visitor` in slabs of `chunk_size` and returns the
/// bytes delivered.
pub fn stream(
    image: &DiskImage,
    runs: &[FsDataRun],
    chunk_size: usize,
    mut visitor: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    let length = usize::try_from(total_length(runs)).unwrap_or(usize::MAX);
    let mut buffer = vec![0; chunk_size.min(length).max(1)];
    let mut offset = 0;
    loop {
        let read = read_into(image, runs, offset, &mut buffer)?;
        if read == 0 {
            return Ok(offset);
        }
        visitor(&buffer[..read])?;
        offset += read as u64;
    }
}

/// Metadata of the file in `runs`. Its type and entropy come from the leading
/// bytes and stay unknown when those cannot be read.
pub fn stat(image: &DiskImage, node_id: &str, runs: Vec<FsDataRun>) -> FsStat {
    let sample = read_range(image, &runs, 0, STAT_SAMPLE).unwrap_or_else(|error| {
        tracing::debug!("cannot sample {node_id}: {error:#}");
        Vec::new()
    });
    build_stat(node_id, total_length(&runs), None, None, &sample, runs)
}
