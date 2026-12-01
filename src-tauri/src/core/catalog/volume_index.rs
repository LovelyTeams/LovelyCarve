//! The application's side of the volume index.
//!
//! The columnar file format, its builder, its reader and the column tests
//! behind every query live in the `volume_index` crate, which knows nothing
//! about the application's types. This module turns an [`FsNode`] into the
//! fields the builder stores and back, builds a volume's index from a walk
//! of it (`build`), and is where the rest of the application asks an index
//! anything: [`open`] gives an [`IndexReader`], and the functions re-exported
//! from `reader` answer from it. Nothing outside the catalog opens an index
//! file itself.
//!
//! A reader is over a columnar index or over a SQLite index of the earlier
//! format. The columnar answers are in `lookup` (listings, counts, node
//! lookups), `directory` (directory pages), `flat` (flat listings and the
//! generic file query) and `scan` (every row for the timeline, the files a
//! search reads). The two engines answer alike, except where the columnar
//! index follows the tree:
//!
//! * a directory's subtree is the rows hanging under it, not the rows whose
//!   lowercase path starts with its own, so two directories whose names
//!   differ in case only do not hold each other's files;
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

pub use build::{
    index_entries, staged_index_path, walk_volume_index, write_or_keep, write_verified,
    IndexOutput, WalkedIndex,
};
pub use reader::{
    category_summary, child_counts, children, children_page, flat_ext_counts, flat_page,
    indexed_page, meta, node_id_for_meta_addr, node_row, node_row_by_path, node_with_parent, open,
    query_files, row_count, subtree_has_file, subtree_has_files, verify, visit_files, visit_rows,
    IndexReader,
};
pub(crate) use types::parent_key;
pub use types::{
    ChildCounts, FileFilter, FileHit, FileScope, FlatExtCounts, FlatIndexPage, FlatPageQuery,
    IndexMeta, IndexSource, IndexedFile, IndexedRow, NodePage, NodeRow,
};

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::Path;

use anyhow::Context;
use tokio_util::sync::CancellationToken;
pub use volume_index::VolumeIndex;
use volume_index::{
    BuildStats, BuiltIndex, Entry, EntryFields, IndexBuilder, IndexError, IndexIdentity,
};

use crate::core::catalog::snapshot::volume_snapshot::{self, PartialOutput, SnapshotEntry};
use crate::core::common::error::Failure;
use crate::core::filesystem::meta_addr;
use crate::core::filesystem::tree::fs_tree::{FsNode, Mactb};

/// How often a snapshot import reports progress and polls cancellation.
const PROGRESS_EVERY: u64 = 4_096;

/// What one index build produced.
#[derive(Debug, Clone)]
pub struct IndexBuild {
    pub rows: u64,
    /// Size of the index file.
    pub bytes: u64,
    /// Time spent in each phase after the rows were collected.
    pub stats: BuildStats,
}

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
        // The index keeps the two address words as stored in `filedb`: the
        // same bits, unsigned.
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

/// Opens the columnar index at `path` for reading. Only the header and the
/// section table are checked; [`open_verified`] also reads the data.
pub fn open_columnar(path: &Path) -> anyhow::Result<VolumeIndex> {
    VolumeIndex::open(path).with_context(|| format!("open volume index {}", path.display()))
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

/// Hands one snapshot entry to `builder`.
pub fn push_entry(builder: &mut IndexBuilder, entry: &SnapshotEntry) -> anyhow::Result<()> {
    builder
        .push(&entry.parent, &entry_fields(&entry.node), &entry.path)
        .with_context(|| format!("index entry {}", entry.node.id))
}

/// Reads every entry of the `.dirz` snapshot at `snapshot_path` into a
/// builder for `source`. The snapshot must be of the same image and volume.
/// `on_progress` receives the number of entries read so far.
pub fn collect_snapshot(
    snapshot_path: &Path,
    source: &IndexSource<'_>,
    mut on_progress: Option<&mut dyn FnMut(u64)>,
    cancel: Option<&CancellationToken>,
) -> anyhow::Result<IndexBuilder> {
    // The header arrives through one callback and the entries through
    // another, so the builder the first creates is shared with the second.
    let builder: RefCell<Option<IndexBuilder>> = RefCell::new(None);
    let mut count = 0u64;
    volume_snapshot::visit_snapshot_entries_checked(
        snapshot_path,
        |header| {
            if header.image_id != source.image_id {
                anyhow::bail!(
                    "snapshot image mismatch: file has {}, expected {}",
                    header.image_id,
                    source.image_id
                );
            }
            if header.volume_key != source.volume_key {
                anyhow::bail!(
                    "snapshot volume mismatch: file has {}, expected {}",
                    header.volume_key,
                    source.volume_key
                );
            }
            *builder.borrow_mut() = Some(IndexBuilder::new(identity_of(
                source,
                header.source_volume_size,
            )));
            Ok(())
        },
        |entry| {
            let mut slot = builder.borrow_mut();
            let builder = slot
                .as_mut()
                .context("snapshot entries arrived before the header")?;
            push_entry(builder, &entry)?;
            count += 1;
            if count.is_multiple_of(PROGRESS_EVERY) {
                if let Some(progress) = on_progress.as_deref_mut() {
                    progress(count);
                }
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    anyhow::bail!(Failure::cancelled("volume index build cancelled"));
                }
            }
            Ok(())
        },
    )
    .with_context(|| format!("read snapshot entries {}", snapshot_path.display()))?;
    if let Some(progress) = on_progress {
        progress(count);
    }
    builder.into_inner().context("snapshot file has no header")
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

/// Builds the index of the `.dirz` snapshot at `snapshot_path` into the new
/// file `output`: collect, lay out, write. Cancellation and failure leave no
/// file behind.
pub fn build_from_snapshot(
    snapshot_path: &Path,
    output: &Path,
    source: &IndexSource<'_>,
    on_progress: Option<&mut dyn FnMut(u64)>,
    cancel: Option<&CancellationToken>,
) -> anyhow::Result<IndexBuild> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        anyhow::bail!(Failure::cancelled("volume index build cancelled"));
    }
    let builder = collect_snapshot(snapshot_path, source, on_progress, cancel)?;
    let built = finish_index(builder, source.truncated, cancel)?;
    let bytes = write_index(&built, output)?;
    Ok(IndexBuild {
        rows: built.row_count(),
        bytes,
        stats: built.stats().clone(),
    })
}

/// Opens the index at `path` and runs the full check on it: checksums, tree
/// shape, strings. For a freshly written file before it is published, and
/// for one that was not built in this session.
pub fn open_verified(path: &Path) -> anyhow::Result<VolumeIndex> {
    let index =
        VolumeIndex::open(path).with_context(|| format!("open volume index {}", path.display()))?;
    index
        .verify()
        .with_context(|| format!("verify volume index {}", path.display()))?;
    Ok(index)
}

/// Test volumes as columnar index files.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};

    use volume_index::{IndexBuilder, FILE_EXTENSION};

    use super::{finish_index, identity_of, push_entry, write_index};
    use crate::core::casework::case_paths::volume_segment;
    use crate::core::catalog::filedb::filedb_store::test_support::source;
    use crate::core::catalog::snapshot::volume_snapshot::SnapshotEntry;

    /// Builds `entries` into `<dir>/index-<volume>.lcx` and returns its path.
    /// The index says it is of the `img` test image, like the SQLite test
    /// indexes.
    pub(crate) fn build_columnar_index(
        dir: &Path,
        volume_key: &str,
        entries: &[SnapshotEntry],
    ) -> PathBuf {
        let path = dir.join(format!(
            "index-{}.{FILE_EXTENSION}",
            volume_segment(volume_key)
        ));
        let mut builder = IndexBuilder::new(identity_of(&source(volume_key), 1024));
        for entry in entries {
            push_entry(&mut builder, entry).expect("push entry");
        }
        let built = finish_index(builder, false, None).expect("lay out index");
        write_index(&built, &path).expect("write index");
        path
    }
}

#[cfg(test)]
mod compare_tests;

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;
    use crate::core::catalog::filedb::filedb_store::test_support::{
        entry, source, write_snapshot_file, write_snapshot_file_with_header,
    };
    use crate::core::catalog::filedb::{filedb_file, filedb_store};
    use crate::core::filesystem::tree::fs_tree::NodeKind;

    /// A volume with the row shapes that need more than plain columns: a
    /// deleted directory, a symlink, a named stream, timestamps in several
    /// spellings and names differing only in case.
    fn varied_entries() -> Vec<SnapshotEntry> {
        let mut docs = entry("part:0", "ntfs:part:0:40", "Docs", NodeKind::Dir, "/Docs");
        docs.node.parent_id = Some("part:0".into());
        docs.node.size = 0;
        docs.node.timestamps = Mactb {
            modified: Some("2024-02-29T23:59:59.123456700+00:00".into()),
            accessed: Some("2024-03-01T00:00:00+00:00".into()),
            created: Some("2019-07-01T08:30:00.500+00:00".into()),
            mft_changed: Some("2024-02-29T23:59:59.123456+00:00".into()),
            birth: Some("2019-07-01T08:30:00.500+00:00".into()),
        };

        let mut report = entry(
            "ntfs:part:0:40",
            "ntfs:part:0:41",
            "Report 10.PDF",
            NodeKind::File,
            "/Docs/Report 10.PDF",
        );
        report.node.parent_id = Some("ntfs:part:0:40".into());
        report.node.size = 5_000_000_000;
        report.node.inode = Some(41);
        report.node.has_snapshot = true;
        report.node.timestamps.modified = Some("2024-05-06T07:08:09Z".into());
        report.node.timestamps.accessed = Some("2024-05-06T07:08:09.120".into());
        report.node.timestamps.created = Some("not a time".into());
        report.node.timestamps.birth = Some(String::new());

        let mut stream = entry(
            "ntfs:part:0:40",
            "ntfs-ads:part:0:41:736563726574",
            "Report 10.PDF:secret (数据流)",
            NodeKind::File,
            "/Docs/Report 10.PDF:secret",
        );
        stream.node.parent_id = Some("ntfs:part:0:41".into());
        stream.node.inode = Some(41);

        let mut lower = entry(
            "ntfs:part:0:40",
            "ntfs:part:0:42",
            "report 2.pdf",
            NodeKind::File,
            "/Docs/report 2.pdf",
        );
        lower.node.deleted = true;
        lower.node.inode = None;

        let mut link = entry(
            "part:0",
            "ntfs:part:0:43",
            "链接",
            NodeKind::Symlink,
            "/链接",
        );
        link.node.link_target = Some("/Docs/Report 10.PDF".into());

        let mut gone = entry("part:0", "ntfs:part:0:44", "gone", NodeKind::Dir, "/gone");
        gone.node.deleted = true;

        let gap = entry(
            "part:0",
            "unalloc:part:0:0x1000:0x2000",
            "未分配空间",
            NodeKind::Unallocated,
            "/未分配空间",
        );
        vec![docs, report, stream, lower, link, gone, gap]
    }

    /// `(parent, path, node as JSON)` of every row, in one fixed order.
    fn rows_of(index: &VolumeIndex) -> Vec<(String, String, serde_json::Value)> {
        let mut rows: Vec<_> = (0..index.row_count())
            .map(|row| {
                let node = node_of(index.entry(row).expect("entry"));
                (
                    index.query_parent_id(row).expect("parent").to_string(),
                    index.path(row).expect("path"),
                    serde_json::to_value(node).expect("node json"),
                )
            })
            .collect();
        rows.sort_by(|left, right| {
            (&left.1, left.2.to_string()).cmp(&(&right.1, right.2.to_string()))
        });
        rows
    }

    fn rows_of_entries(entries: &[SnapshotEntry]) -> Vec<(String, String, serde_json::Value)> {
        let mut rows: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    entry.parent.clone(),
                    entry.path.clone(),
                    serde_json::to_value(&entry.node).expect("node json"),
                )
            })
            .collect();
        rows.sort_by(|left, right| {
            (&left.1, left.2.to_string()).cmp(&(&right.1, right.2.to_string()))
        });
        rows
    }

    #[test]
    fn nodes_and_paths_round_trip_through_an_index() {
        let entries = varied_entries();
        let mut builder = IndexBuilder::new(identity_of(&source("part:0"), 1 << 30));
        for entry in &entries {
            push_entry(&mut builder, entry).expect("push");
        }
        let index = finish_index(builder, false, None)
            .expect("finish")
            .into_index()
            .expect("open");
        index.verify().expect("verify");
        assert_eq!(rows_of(&index), rows_of_entries(&entries));

        // The address words are the ones the SQLite index stores.
        let stream = index
            .row_by_nid("ntfs-ads:part:0:41:736563726574")
            .expect("lookup")
            .expect("present");
        let stored = index.entry(stream).expect("entry");
        assert_eq!(stored.meta_addr, 41);
        assert_eq!(stored.meta_addr_high, meta_addr::fnv1a64(b"secret"));
        assert_eq!(
            index.row_by_meta_addr(41, 0),
            index.row_by_nid("ntfs:part:0:41").expect("lookup")
        );
        let gap = index
            .row_by_nid("unalloc:part:0:0x1000:0x2000")
            .expect("lookup")
            .expect("present");
        let stored = index.entry(gap).expect("entry");
        assert_eq!((stored.meta_addr, stored.meta_addr_high), (0x1000, 0x2000));
    }

    /// `(parent, path, node as JSON)` of every row of a SQLite index.
    fn sqlite_rows(connection: &Connection) -> Vec<(String, String, serde_json::Value)> {
        let mut statement = connection
            .prepare("SELECT pid, full_path, node_json FROM filedb")
            .expect("prepare");
        let mut rows: Vec<(String, String, serde_json::Value)> = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .expect("query")
            .map(|row| {
                let (parent, path, node) = row.expect("row");
                (
                    parent,
                    path,
                    serde_json::from_str(&node).expect("node json"),
                )
            })
            .collect();
        rows.sort_by(|left, right| {
            (&left.1, left.2.to_string()).cmp(&(&right.1, right.2.to_string()))
        });
        rows
    }

    #[test]
    fn a_snapshot_gives_the_same_rows_in_both_index_formats() {
        let directory = tempfile::tempdir().expect("tempdir");
        let snapshot = directory.path().join("tree.dirz");
        let entries = varied_entries();
        write_snapshot_file(&snapshot, &entries);
        let mut index_source = source("part:0");
        index_source.truncated = true;

        let output = directory.path().join("index.lcx");
        let mut seen = 0;
        let mut progress = |count| seen = count;
        let build =
            build_from_snapshot(&snapshot, &output, &index_source, Some(&mut progress), None)
                .expect("build");
        assert_eq!(
            (build.rows, seen),
            (entries.len() as u64, entries.len() as u64)
        );
        assert_eq!(build.bytes, std::fs::metadata(&output).expect("stat").len());
        let index = open_verified(&output).expect("open");
        assert!(index.summary().truncated);
        assert_eq!(index.identity().volume_key, "part:0");
        assert_eq!(index.identity().source_volume_size, 1024);

        let sqlite = directory.path().join("index.db");
        filedb_store::build_index(&snapshot, &sqlite, &index_source, None, None).expect("sqlite");
        let connection = filedb_file::open_reader(&sqlite).expect("open sqlite");
        assert_eq!(rows_of(&index), sqlite_rows(&connection));

        assert!(
            build_from_snapshot(&snapshot, &output, &index_source, None, None).is_err(),
            "an existing file is never overwritten"
        );
        assert!(output.exists(), "and it is left in place");
    }

    #[test]
    fn a_foreign_snapshot_or_a_cancelled_build_leaves_no_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let output = directory.path().join("index.lcx");

        let foreign = directory.path().join("foreign.dirz");
        let mut header = filedb_store::test_support::header();
        header.volume_key = "part:9".into();
        write_snapshot_file_with_header(&foreign, &header, &varied_entries());
        let error = build_from_snapshot(&foreign, &output, &source("part:0"), None, None)
            .expect_err("volume mismatch");
        assert!(format!("{error:#}").contains("snapshot volume mismatch"));
        assert!(!output.exists());

        let snapshot = directory.path().join("tree.dirz");
        write_snapshot_file(&snapshot, &varied_entries());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = build_from_snapshot(&snapshot, &output, &source("part:0"), None, Some(&cancel))
            .expect_err("cancelled");
        assert!(format!("{error:#}").contains("cancelled"));
        assert!(!output.exists());

        // Cancelled after the rows were collected: still no file.
        let builder = collect_snapshot(&snapshot, &source("part:0"), None, None).expect("collect");
        assert!(finish_index(builder, false, Some(&cancel)).is_err());
        assert!(!output.exists());
    }
}
