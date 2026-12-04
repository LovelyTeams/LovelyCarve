//! Where the content of data streams lies in the volume, for reads that jump
//! around in them.
//!
//! The run list of a stream can only be followed from its start, and that of a
//! badly fragmented file is spread over many file records. A stream read at
//! several places is therefore mapped once and looked up from then on. The
//! first read of a stream still follows the list: most volumes are opened for
//! a single one.
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::ensure;

use super::*;
use crate::core::common::error::Failure;
use crate::core::evidence::image::Traced;

/// Limits of the maps a volume keeps.
const MAX_LAYOUTS: usize = 256;
const MAX_LAYOUT_RUNS: usize = 1 << 18;

/// Bytes of a stream stored in one piece.
struct StoredRun {
    /// Place in the stream.
    offset: u64,
    length: u64,
    /// Place in the volume.
    position: u64,
}

/// A stream whose bytes are stored as they are.
pub(super) struct StreamLayout {
    length: u64,
    /// The content reads as zero from here on.
    initialized: u64,
    /// Where the mapping ends. What no run covers before it is a hole.
    mapped: u64,
    runs: Vec<StoredRun>,
}

impl StreamLayout {
    pub(super) fn len(&self) -> u64 {
        self.length
    }

    /// Fills `buffer` from stream offset `offset` and returns the bytes read,
    /// fewer than `buffer.len()` only at the end of the stream.
    pub(super) fn read_into(
        &self,
        fs: &mut PartitionReader<'_>,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize> {
        let length = self.length.saturating_sub(offset).min(buffer.len() as u64) as usize;
        let stored = self.initialized.saturating_sub(offset).min(length as u64) as usize;
        ensure!(
            stored as u64 <= self.mapped.saturating_sub(offset),
            Failure::corrupt(format!(
                "truncated NTFS data stream at byte {}",
                self.mapped
            ))
        );
        let mut filled = 0;
        let mut next = self
            .runs
            .partition_point(|run| run.offset + run.length <= offset);
        while filled < stored {
            let at = offset + filled as u64;
            let left = (stored - filled) as u64;
            match self.runs.get(next) {
                Some(run) if run.offset <= at => {
                    let inside = at - run.offset;
                    let wanted = left.min(run.length - inside) as usize;
                    fs.seek(SeekFrom::Start(run.position + inside))?;
                    fs.read_exact(&mut buffer[filled..filled + wanted])
                        .map_err(|err| anyhow!("NTFS stream read at byte {at}: {err}"))?;
                    filled += wanted;
                    next += 1;
                }
                hole => {
                    let end = hole.map_or(u64::MAX, |run| run.offset);
                    let wanted = left.min(end - at) as usize;
                    buffer[filled..filled + wanted].fill(0);
                    filled += wanted;
                }
            }
        }
        buffer[stored..length].fill(0);
        Ok(length)
    }
}

/// The maps of the streams read more than once.
#[derive(Default)]
pub(super) struct StreamLayouts {
    /// The record and stream opened last.
    last: Option<(u64, String)>,
    /// `None` for a stream that cannot be mapped.
    known: HashMap<(u64, String), Traced<Option<Arc<StreamLayout>>>>,
    runs: usize,
}

impl NtfsVolume<'_> {
    /// The map of a stream that was opened before. `None` when this is its
    /// first use, or it has no map (see [`Self::layout`]).
    pub(super) fn layout_if_reopened(
        &self,
        record_number: u64,
        stream_name: &str,
    ) -> Option<Arc<StreamLayout>> {
        let mut layouts = self.layouts.lock();
        let reopened = layouts
            .last
            .as_ref()
            .is_some_and(|(record, stream)| *record == record_number && stream == stream_name);
        if !reopened {
            let key = (record_number, stream_name.to_string());
            let known = layouts.known.get(&key).and_then(|held| held.get().clone());
            layouts.last = Some(key);
            return known;
        }
        drop(layouts);
        self.layout(record_number, stream_name)
    }

    /// The map of a stream. `None` for one that has to be decoded, that lies
    /// in its file record or whose run list is damaged: what can be read of
    /// those, the stream reader finds.
    pub(super) fn layout(
        &self,
        record_number: u64,
        stream_name: &str,
    ) -> Option<Arc<StreamLayout>> {
        let key = (record_number, stream_name.to_string());
        if let Some(held) = self.layouts.lock().known.get(&key) {
            return held.get().clone();
        }
        let traced = Traced::of(|| match self.read_layout(record_number, stream_name) {
            Ok(layout) => layout.map(Arc::new),
            Err(err) => {
                tracing::debug!("NTFS stream {record_number}:{stream_name} not mapped: {err:#}");
                None
            }
        });
        let layout = traced.get().clone();
        let runs = layout.as_ref().map_or(0, |layout| layout.runs.len());
        let mut layouts = self.layouts.lock();
        if layouts.known.len() == MAX_LAYOUTS || layouts.runs + runs > MAX_LAYOUT_RUNS {
            layouts.known.clear();
            layouts.runs = 0;
        }
        layouts.runs += runs;
        layouts.known.insert(key, traced);
        layout
    }

    fn read_layout(&self, record_number: u64, stream_name: &str) -> Result<Option<StreamLayout>> {
        let mut fs = self.reader();
        let file = self.ntfs.file(&mut fs, record_number)?;
        let data_item = file
            .data(&mut fs, stream_name)
            .ok_or_else(|| missing_stream_error(record_number, stream_name))??;
        let attribute = data_item.to_attribute()?;
        // Opening the stream makes every check its reader depends on.
        let stream = super::logical_stream::LogicalStream::new(
            &attribute,
            &file,
            &mut fs,
            self.ntfs.cluster_size(),
            record_number,
        )?;
        let Some(storage) = attribute.storage_info()?.filter(|_| stream.is_plain()) else {
            return Ok(None);
        };
        let mut runs: Vec<StoredRun> = Vec::new();
        let mut mapped = 0;
        for extent in attribute.data_extents(&mut fs)? {
            mapped = extent.logical_offset + extent.allocated_size;
            let Some(position) = extent.data_position.value() else {
                continue;
            };
            match runs.last_mut() {
                Some(run)
                    if run.offset + run.length == extent.logical_offset
                        && run.position + run.length == position.get() =>
                {
                    run.length += extent.allocated_size;
                }
                _ => runs.push(StoredRun {
                    offset: extent.logical_offset,
                    length: extent.allocated_size,
                    position: position.get(),
                }),
            }
        }
        Ok(Some(StreamLayout {
            length: attribute.value_length(),
            initialized: storage.initialized_size,
            mapped,
            runs,
        }))
    }
}
