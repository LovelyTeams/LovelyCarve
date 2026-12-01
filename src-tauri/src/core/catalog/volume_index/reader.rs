//! Opening a volume index, and what it says about itself.
//!
//! The answers to the questions the rest of the application asks an index
//! are in `lookup`, `directory`, `flat` and `scan`; each takes the opened
//! index.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use volume_index::VolumeIndex;

use super::types::IndexMeta;

/// An opened volume index. Cloning it shares the mapping.
pub type IndexReader = Arc<VolumeIndex>;

/// Opens the index file at `path` for reading: the file is mapped, and its
/// header and section table are checked ([`verify`] reads everything).
/// Nothing is kept between calls: the mapping goes when the reader is
/// dropped.
pub fn open(path: &Path) -> anyhow::Result<IndexReader> {
    VolumeIndex::open(path)
        .map(Arc::new)
        .with_context(|| format!("open volume index {}", path.display()))
}

/// What the index says about itself: the volume it covers, the walk it came
/// from and how many rows it holds.
pub fn meta(index: &VolumeIndex) -> IndexMeta {
    let identity = index.identity();
    let summary = index.summary();
    IndexMeta {
        image_id: identity.image_id.clone(),
        volume_key: identity.volume_key.clone(),
        vol_id: identity.vol_id,
        built_at: identity.built_at.clone(),
        fingerprint: identity.fingerprint.clone(),
        entry_count: summary.entry_count,
        truncated: summary.truncated,
        indexed_at: identity.indexed_at.clone(),
    }
}

/// Runs the full check on the index: every section's checksum, the tree
/// shape, the strings and the row orders.
pub fn verify(index: &VolumeIndex) -> anyhow::Result<()> {
    index.verify().context("verify volume index")
}
