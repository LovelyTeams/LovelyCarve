//! Building a volume's index: the rows of a walk go straight into the
//! columnar builder, and the laid-out index is written as one file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use tokio_util::sync::CancellationToken;
use volume_index::{BuiltIndex, IndexBuilder, IndexIdentity, VolumeIndex, FILE_EXTENSION};

use super::{
    finish_index, identity_of, open, push_entry, push_gaps, verify, write_index, IndexSource,
};
use crate::core::casework::case_paths;
use crate::core::catalog::snapshot::volume_snapshot::{
    self, PartialOutput, RowSink, SnapshotEntry,
};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;

/// The rows of a volume walk, collected for an index.
struct IndexSink {
    identity: IndexIdentity,
    builder: IndexBuilder,
}

impl IndexSink {
    fn new(identity: IndexIdentity) -> Self {
        Self {
            builder: IndexBuilder::new(identity.clone()),
            identity,
        }
    }
}

impl RowSink for IndexSink {
    fn push(&mut self, entry: &SnapshotEntry) -> anyhow::Result<()> {
        push_entry(&mut self.builder, entry)
    }

    fn reserve(&mut self, rows: usize) {
        self.builder.reserve(rows);
    }

    fn restart(&mut self) -> anyhow::Result<()> {
        self.builder = IndexBuilder::new(self.identity.clone());
        Ok(())
    }
}

/// A walked volume laid out as an index, not yet written anywhere.
pub struct WalkedIndex {
    pub built: BuiltIndex,
    pub entry_count: u64,
    /// The walk stopped at its entry cap.
    pub truncated: bool,
    /// The live directories the walk could not read.
    pub unreadable: UnreadableDirectories,
    /// Size of the source volume when it was walked.
    pub source_volume_size: u64,
}

/// Walks the volume `source` names on `image` and lays its rows out as an
/// index. `on_walked` receives the running row count; `on_laying_out` is
/// called once with the final count, when the walk is over and the layout
/// begins. `source.truncated` is not read: the walk says whether it was cut
/// short.
pub fn walk_volume_index(
    image: &Arc<EvidenceSession>,
    source: &IndexSource<'_>,
    max_entries: usize,
    cancel: &CancellationToken,
    on_walked: &mut dyn FnMut(u64),
    on_laying_out: &mut dyn FnMut(u64),
) -> anyhow::Result<WalkedIndex> {
    let source_volume_size = volume_snapshot::source_volume_size(image, source.volume_key);
    let mut sink = IndexSink::new(identity_of(source, source_volume_size));
    let outcome = volume_snapshot::walk_volume(
        image,
        source.volume_key,
        &mut sink,
        max_entries,
        cancel,
        on_walked,
    )?;
    push_gaps(&mut sink.builder, &outcome);
    on_laying_out(outcome.entry_count);
    // The walk has returned, so whatever it held (the edges of an NTFS
    // volume, the records of an APFS one) is freed before the layout.
    let built = finish_index(sink.builder, outcome.truncated, Some(cancel))?;
    Ok(WalkedIndex {
        built,
        entry_count: outcome.entry_count,
        truncated: outcome.truncated,
        unreadable: outcome.unreadable.into_iter().collect(),
        source_volume_size,
    })
}

/// Lays `entries` out as the index of `source`, a volume of
/// `source_volume_size` bytes walked in full.
pub fn index_entries(
    entries: impl IntoIterator<Item = SnapshotEntry>,
    source: &IndexSource<'_>,
    source_volume_size: u64,
) -> anyhow::Result<BuiltIndex> {
    let mut builder = IndexBuilder::new(identity_of(source, source_volume_size));
    for entry in entries {
        push_entry(&mut builder, &entry)?;
    }
    finish_index(builder, source.truncated, None)
}

/// Writes `built` to the new file `output`, then reads the file back and
/// runs the full check on it: what is published is what was laid out. A file
/// that fails the check is removed.
pub fn write_verified(built: &BuiltIndex, output: &Path) -> anyhow::Result<()> {
    write_index(built, output)?;
    // Dropping the guard removes the file again.
    let written = PartialOutput::new(output);
    // The mapping is gone before the guard can go off.
    open(output).and_then(|index| verify(&index))?;
    written.keep();
    Ok(())
}

/// Where a laid-out index ended up.
pub enum IndexOutput {
    /// Written to the file asked for.
    File,
    /// The file could not be written, so the index is kept in memory: it
    /// answers the same queries for as long as it is held.
    Memory {
        index: Arc<VolumeIndex>,
        /// Why the file was not written.
        failure: String,
    },
}

/// Writes `built` to the new file `output` ([`write_verified`]), or keeps it
/// in memory when the file cannot be written (a full disk, a directory that
/// went away).
pub fn write_or_keep(built: BuiltIndex, output: &Path) -> anyhow::Result<IndexOutput> {
    match write_verified(&built, output) {
        Ok(()) => Ok(IndexOutput::File),
        Err(error) => {
            let failure = format!("{error:#}");
            tracing::warn!("volume index kept in memory: {failure}");
            let index = built
                .into_index()
                .context("keep the volume index in memory")?;
            Ok(IndexOutput::Memory {
                index: Arc::new(index),
                failure,
            })
        }
    }
}

/// The path of a new index file in a staging directory:
/// `<volume>-<token>.lcx`.
pub fn staged_index_path(staging_dir: &Path, volume_key: &str) -> PathBuf {
    staging_dir.join(format!(
        "{}-{}.{FILE_EXTENSION}",
        case_paths::volume_segment(volume_key),
        case_paths::new_token()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::catalog::volume_index::test_support::{entry, source};
    use crate::core::filesystem::tree::fs_tree::NodeKind;

    #[test]
    fn a_restarted_sink_holds_only_the_rows_of_the_second_walk() {
        let mut sink = IndexSink::new(identity_of(&source("part:0"), 1024));
        sink.push(&entry("part:0", "half", "half", NodeKind::File, "/half"))
            .expect("push");
        sink.restart().expect("restart");
        sink.push(&entry("part:0", "whole", "whole", NodeKind::File, "/whole"))
            .expect("push");
        let index = finish_index(sink.builder, false, None)
            .expect("lay out")
            .into_index()
            .expect("open");
        assert_eq!(index.row_count(), 1);
        assert_eq!(index.nid(0).expect("nid"), "whole");
        assert_eq!(index.identity().volume_key, "part:0");
    }

    #[test]
    fn an_unwritable_file_keeps_the_index_in_memory() {
        let directory = tempfile::tempdir().expect("tempdir");
        let built = index_entries(
            [entry("part:0", "file-a", "a", NodeKind::File, "/a")],
            &source("part:0"),
            1024,
        )
        .expect("lay out");
        // The directory of the file does not exist.
        let output = directory.path().join("absent").join("index.lcx");
        let IndexOutput::Memory { index, failure } = write_or_keep(built, &output).expect("keep")
        else {
            panic!("the file cannot be written");
        };
        assert!(failure.contains("write volume index"), "{failure}");
        assert!(!output.exists());
        assert_eq!(index.row_count(), 1);
        index
            .verify()
            .expect("an index in memory passes the full check");
    }

    #[test]
    fn a_written_file_is_checked_and_never_overwritten() {
        let directory = tempfile::tempdir().expect("tempdir");
        let output = directory.path().join("index.lcx");
        let lay_out = || {
            index_entries(
                [entry("part:0", "file-a", "a", NodeKind::File, "/a")],
                &source("part:0"),
                1024,
            )
            .expect("lay out")
        };
        assert!(matches!(
            write_or_keep(lay_out(), &output).expect("write"),
            IndexOutput::File
        ));
        let written = std::fs::read(&output).expect("read");
        // A second index never replaces the file: it stays in memory.
        assert!(matches!(
            write_or_keep(lay_out(), &output).expect("keep"),
            IndexOutput::Memory { .. }
        ));
        assert!(write_verified(&lay_out(), &output).is_err());
        assert_eq!(std::fs::read(&output).expect("read"), written);
    }
}
