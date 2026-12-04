//! The application's side of the volume index.
//!
//! A volume index is one read-only file per walked volume. The file format,
//! its builder, its reader and the column tests behind every query live in
//! the `volume_index` crate, which knows nothing about the application's
//! types. This module turns an [`FsNode`] into the fields the builder stores
//! and back, builds a volume's index from a walk of it (`build`), and is
//! where the rest of the application asks an index anything: [`open`] gives
//! an [`IndexReader`], and the functions re-exported here answer from it.
//! Nothing outside the catalog opens an index file itself.
//!
//! The answers are in `lookup` (listings, counts, node lookups), `directory`
//! (directory pages), `flat` (flat listings and the generic file query),
//! `scan` (every row for the timeline, the files a search reads) and
//! `unreadable` (the directories the walk could not read). They follow the
//! tree the walk recorded:
//!
//! * a directory's subtree is the rows hanging under it, so two directories
//!   whose names differ in case only do not hold each other's files;
//! * below a directory, a keyword or path filter reads paths relative to
//!   that directory, as a live walk does;
//! * whether a subtree holds a file is read from counts kept per directory,
//!   so it is known for subtrees of any size;
//! * rows sharing a node id (the names of one hard-linked file) tie in every
//!   order, and come in row order.

mod build;
mod directory;
mod filters;
mod flat;
mod lookup;
mod reader;
mod scan;
mod types;
mod unreadable;

pub use build::{
    index_entries, staged_index_path, walk_volume_index, write_or_keep, write_verified,
    IndexOutput, WalkedIndex,
};
pub use directory::indexed_page;
pub use flat::{flat_ext_counts, flat_page, query_files};
pub use lookup::{
    category_summary, child_counts, children, children_page, node_id_for_meta_addr, node_row,
    node_row_by_path, subtree_has_file, subtree_has_files,
};
pub use reader::{meta, open, verify, IndexReader};
pub use scan::{node_with_parent, row_count, visit_files, visit_nodes, visit_rows};
pub(crate) use types::parent_key;
pub use types::{
    ChildCounts, FileFilter, FileHit, FileScope, FlatExtCounts, FlatIndexPage, FlatPageQuery,
    IndexMeta, IndexSource, IndexedFile, IndexedNode, IndexedRow, NodePage, NodeRow,
};
pub use unreadable::unreadable;

use std::borrow::Cow;
use std::path::Path;

use anyhow::Context;
use tokio_util::sync::CancellationToken;
pub use volume_index::{BuiltIndex, VolumeIndex};
use volume_index::{Entry, EntryFields, IndexBuilder, IndexError, IndexIdentity};

use crate::core::catalog::snapshot::volume_snapshot::{PartialOutput, SnapshotEntry, WalkOutcome};
use crate::core::common::error::Failure;
use crate::core::filesystem::meta_addr;
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb};

/// The fields of `node` as the index stores them. Its timestamps go in the
/// order of `volume_index::TimeField`.
pub fn entry_fields(node: &FsNode) -> EntryFields<'_> {
    let (address, address_high) = meta_addr::classify(&node.id).columns();
    let times = &node.timestamps;
    EntryFields {
        id: &node.id,
        name: &node.name,
        parent_id: node.parent_id.as_deref(),
        kind: filters::entry_kind(node.kind),
        size: node.size,
        deleted: node.deleted,
        inode: node.inode,
        timestamps: [
            times.modified.as_deref(),
            times.accessed.as_deref(),
            times.mft_changed.as_deref(),
            times.created.as_deref(),
            times.birth.as_deref(),
        ],
        link_target: node.link_target.as_deref(),
        has_snapshot: node.has_snapshot,
        // The index keeps the two words of a metadata address as their
        // unsigned bits.
        meta_addr: u64::from_ne_bytes(address.to_ne_bytes()),
        meta_addr_high: u64::from_ne_bytes(address_high.to_ne_bytes()),
    }
}

/// The node an index row stands for, equal to the one the walk produced.
pub fn node_of(entry: Entry<'_>) -> FsNode {
    let [modified, accessed, mft_changed, created, birth] =
        entry.timestamps.map(|text| text.map(Cow::into_owned));
    FsNode {
        id: entry.id.to_string(),
        name: entry.name.to_string(),
        parent_id: entry.parent_id.map(str::to_string),
        kind: filters::node_kind(entry.kind),
        size: entry.size,
        deleted: entry.deleted,
        inode: entry.inode,
        timestamps: Mactb {
            modified,
            accessed,
            created,
            mft_changed,
            birth,
        },
        link_target: entry.link_target.map(str::to_string),
        has_snapshot: entry.has_snapshot,
    }
}

/// The node of `row`, as the walk produced it.
pub(crate) fn node_at(index: &VolumeIndex, row: u32) -> anyhow::Result<FsNode> {
    Ok(node_of(index.entry(row)?))
}

/// The identity an index of `source` carries.
pub fn identity_of(source: &IndexSource<'_>, source_volume_size: u64) -> IndexIdentity {
    IndexIdentity {
        image_id: source.image_id.to_string(),
        volume_key: source.volume_key.to_string(),
        vol_id: source.vol_id,
        built_at: source.built_at.to_string(),
        fingerprint: source.fingerprint.to_string(),
        indexed_at: crate::core::casework::case_ledger::now(),
        source_volume_size,
    }
}

/// Hands one row of a walk to `builder`.
pub fn push_entry(builder: &mut IndexBuilder, entry: &SnapshotEntry) -> anyhow::Result<()> {
    builder
        .push(&entry.parent, &entry_fields(&entry.node), &entry.path)
        .with_context(|| format!("index entry {}", entry.node.id))
}

/// Tells `builder` which live directories the rows of a walk do not answer
/// for.
pub fn push_gaps(builder: &mut IndexBuilder, outcome: &WalkOutcome) {
    for node_id in &outcome.unlisted {
        builder.unlisted(node_id);
    }
    for directory in &outcome.unreadable {
        builder.unreadable(&directory.node_id, &directory.path, &directory.error);
    }
}

/// Sorts and lays out the rows `builder` collected. `truncated` records that
/// the walk stopped at its entry cap.
pub fn finish_index(
    builder: IndexBuilder,
    truncated: bool,
    cancel: Option<&CancellationToken>,
) -> anyhow::Result<BuiltIndex> {
    let cancelled = || cancel.is_some_and(CancellationToken::is_cancelled);
    builder
        .finish(truncated, &cancelled)
        .map_err(|error| match error {
            IndexError::Cancelled => {
                anyhow::anyhow!(Failure::cancelled("volume index build cancelled"))
            }
            other => anyhow::Error::new(other).context("lay out volume index"),
        })
}

/// Writes `built` to the new file `output` and flushes it. `output` must not
/// exist; an existing file is left untouched. A file this call created is
/// removed again when writing fails.
pub fn write_index(built: &BuiltIndex, output: &Path) -> anyhow::Result<u64> {
    built.write_to(output).map_err(|error| {
        // The file is created with `create_new`, so "already exists" is the
        // one failure that leaves somebody else's file at `output`.
        let foreign = matches!(
            &error,
            IndexError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists
        );
        if !foreign {
            // Dropping the guard removes the partial file and logs a failure.
            drop(PartialOutput::new(output));
        }
        anyhow::Error::new(error).context(format!("write volume index {}", output.display()))
    })
}

/// Test volumes: rows, and index files built from them.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};

    use volume_index::FILE_EXTENSION;

    use super::{index_entries, write_verified, IndexSource};
    use crate::core::casework::case_paths::volume_segment;
    use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;
    use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb, NodeKind};

    /// A live node of 123 bytes with inode 42 and no timestamps.
    pub(crate) fn node(id: &str, name: &str, kind: NodeKind) -> FsNode {
        FsNode {
            id: id.to_string(),
            name: name.to_string(),
            parent_id: None,
            kind,
            size: 123,
            deleted: false,
            inode: Some(42),
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        }
    }

    /// A walked row: [`node`] listed under `parent` at `path`.
    pub(crate) fn entry(
        parent: &str,
        id: &str,
        name: &str,
        kind: NodeKind,
        path: &str,
    ) -> SnapshotEntry {
        SnapshotEntry {
            parent: parent.to_string(),
            node: node(id, name, kind),
            path: path.to_string(),
        }
    }

    /// A `part:0` volume: `/a`, `/b/c` and the empty directory `/b/empty`.
    pub(crate) fn entries() -> Vec<SnapshotEntry> {
        vec![
            entry("part:0", "dir-b", "b", NodeKind::Dir, "/b"),
            entry("part:0", "file-a", "a", NodeKind::File, "/a"),
            entry("dir-b", "empty", "empty", NodeKind::Dir, "/b/empty"),
            entry("dir-b", "file-c", "c", NodeKind::File, "/b/c"),
        ]
    }

    /// The index source of `volume_key` on the `img` test image.
    pub(crate) fn source(volume_key: &str) -> IndexSource<'_> {
        IndexSource {
            image_id: "img",
            volume_key,
            vol_id: 0,
            built_at: "2026-07-27T00:00:00Z",
            fingerprint: "sha256:fp",
            truncated: false,
        }
    }

    /// Builds `entries` into `<dir>/index-<volume>.lcx`, as the index of a
    /// 1024-byte volume of the `img` test image, and returns its path.
    pub(crate) fn build_test_index(
        dir: &Path,
        volume_key: &str,
        entries: &[SnapshotEntry],
    ) -> PathBuf {
        let path = dir.join(format!(
            "index-{}.{FILE_EXTENSION}",
            volume_segment(volume_key)
        ));
        let built = index_entries(entries.iter().cloned(), &source(volume_key), 1024)
            .expect("lay out index");
        write_verified(&built, &path).expect("write index");
        path
    }
}

#[cfg(test)]
mod flat_tests;
#[cfg(test)]
mod lookup_tests;
#[cfg(test)]
mod reference_tests;
#[cfg(test)]
mod tests;
