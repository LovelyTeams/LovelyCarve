//! Volume walks — point-in-time enumerations of a single volume's
//! file/directory tree.
//!
//! Walking a live filesystem to list a directory is cheap per-click but
//! expensive in aggregate (millions of records on a large NTFS volume), and
//! the result vanishes when the process exits. [`walk_volume`] enumerates the
//! whole tree once and hands every row to a [`RowSink`]; the volume index
//! (`core::catalog::volume_index`) is built from those rows, so that browsing
//! the same volume later is served without re-walking — while file *contents*
//! are still read from the live image (node ids round-trip through
//! [`crate::core::filesystem::tree::fs_tree`]).
//!
//! A row is filed under the *query parent id* it was listed under (the exact
//! `parent_id` the frontend passes to `fs_children`), not under
//! `FsNode.parent_id` — so a listing served from the index is byte-for-byte
//! what a live `children_for_image` call would have returned.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::core::evidence::image::PartitionKind;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::fs_all::ROOT_VOLUME_KEY;
use crate::core::filesystem::tree::fs_tree::{
    open_ntfs_volume_for_key, FsNode, FsSession, Mactb, NodeKind,
};
use crate::core::filesystem::tree::unreadable::UnreadableDirectory;
use crate::core::filesystem::volumes::ntfs::{NtfsAdsStream, NtfsTreeEdge, NtfsVolume};

/// Safety cap so an automatic walk of a multi-terabyte volume can't run
/// forever or fill the disk. When hit, the walk is `truncated` and names the
/// directories it did not list, which are then listed live.
pub const DEFAULT_MAX_SNAPSHOT_ENTRIES: usize = 5_000_000;

/// How often a walk reports progress to its callback (every Nth entry).
/// The command layer throttles by wall-clock on top of this.
pub(crate) const PROGRESS_EVERY: u64 = 4_096;

/// A `parent_id` that `children_for_image` accepts — `"part:2"`, `"root"`,
/// etc. This is the unit a walk covers and the key its index is filed under.
pub use crate::core::common::ids::VolumeKey;

/// One node of a walk, paired with the query parent it was listed under and
/// its full path within the volume.
#[derive(Debug, Clone)]
pub struct SnapshotEntry {
    /// The `parent_id` passed to `children_for_image` to obtain `node`.
    pub parent: String,
    pub node: FsNode,
    pub path: String,
}

/// Takes the rows of a volume walk.
///
/// A walk pushes every row it finds exactly once, a directory before the
/// rows below it. When a specialised walk fails part-way the generic walk
/// starts over and calls [`restart`](Self::restart) first: the sink then
/// forgets every row it was given.
pub trait RowSink {
    /// Takes one row. An error ends the walk.
    fn push(&mut self, entry: &SnapshotEntry) -> anyhow::Result<()>;

    /// Says that about `rows` rows are coming, so that a sink that keeps them
    /// can make room at once. Walks that do not know leave it out.
    fn reserve(&mut self, _rows: usize) {}

    /// Forgets every row pushed so far.
    fn restart(&mut self) -> anyhow::Result<()>;
}

/// The rows of a walk, kept in walk order.
impl RowSink for Vec<SnapshotEntry> {
    fn push(&mut self, entry: &SnapshotEntry) -> anyhow::Result<()> {
        Vec::push(self, entry.clone());
        Ok(())
    }

    fn restart(&mut self) -> anyhow::Result<()> {
        self.clear();
        Ok(())
    }
}

/// What a volume walk handed to its sink, and the live directories its rows
/// do not answer for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkOutcome {
    pub entry_count: u64,
    /// The walk stopped at its entry cap.
    pub truncated: bool,
    /// The query parent ids a truncated walk did not list in full.
    pub unlisted: Vec<String>,
    /// The directories that could not be read. The volume's top level has an
    /// empty path.
    pub unreadable: Vec<UnreadableDirectory>,
}

/// The partition whose index holds an LVM logical volume (`lvm:N:M` →
/// `part:N`); `None` for every other key. Walking an LVM partition descends
/// into its logical volumes, so each one is a subtree of the partition's
/// index. An index of its own would hold the same files a second time, and
/// every search over the evidence would read them twice.
pub fn logical_volume_partition(volume_key: &str) -> Option<VolumeKey> {
    let (partition, _) = crate::core::filesystem::volumes::lvm::parse_lvm_id(volume_key)?;
    Some(format!("part:{partition}").into())
}

/// The volumes of an image that get an index: the partitions with a file
/// system that can be read, or the single `root` of a logical source. An
/// encrypted partition is one once it is unlocked. A multi-device file system
/// is indexed once, through the partition that opens it.
pub fn browsable_volume_keys(image: &EvidenceSession) -> Vec<VolumeKey> {
    if image.docker.is_some()
        || image.folder.is_some()
        || image.tar.is_some()
        || image.zip.is_some()
        || image.sevenz.is_some()
        || image.ad1.is_some()
    {
        return vec![ROOT_VOLUME_KEY.into()];
    }
    let browsable = image.partitions.iter().filter(|partition| {
        let key = format!("part:{}", partition.id);
        partition.opens_volume()
            && match image.decrypted_session_for_node(&key) {
                Some(plaintext) => plaintext
                    .partitions
                    .iter()
                    .any(|part| holds_files(part.kind)),
                None => holds_files(partition.kind),
            }
    });
    browsable
        .map(|partition| format!("part:{}", partition.id).into())
        .collect()
}

/// Whether a partition of this kind, if it is not encrypted, has files.
fn holds_files(kind: PartitionKind) -> bool {
    matches!(
        kind,
        PartitionKind::Ext4
            | PartitionKind::Btrfs
            | PartitionKind::Fat32
            | PartitionKind::Fat12
            | PartitionKind::Fat16
            | PartitionKind::ExFat
            | PartitionKind::Cdfs
            | PartitionKind::Squashfs
            | PartitionKind::Cramfs
            | PartitionKind::Ubifs
            | PartitionKind::Jffs2
            | PartitionKind::Yaffs2
            | PartitionKind::Yaffs1
            | PartitionKind::Erofs
            | PartitionKind::F2fs
            | PartitionKind::Qnx4
            | PartitionKind::Qnx6
            | PartitionKind::QnxEtfs
            | PartitionKind::QnxEfs
            | PartitionKind::Udf
            | PartitionKind::Hfs
            | PartitionKind::Mfs
            | PartitionKind::Littlefs
            | PartitionKind::Spiffs
            | PartitionKind::Hammer
            | PartitionKind::Hammer2
            | PartitionKind::Jfs
            | PartitionKind::Reiserfs
            | PartitionKind::Reiser4
            | PartitionKind::Amiga
            | PartitionKind::Befs
            | PartitionKind::Gfs1
            | PartitionKind::Gfs2
            | PartitionKind::Ocfs1
            | PartitionKind::Ocfs2
            | PartitionKind::Nilfs2
            | PartitionKind::Bcachefs
            | PartitionKind::Vmfs
            | PartitionKind::Hpfs
            | PartitionKind::Vxfs
            | PartitionKind::AixJfs
            | PartitionKind::UnixwareBfs
            | PartitionKind::Xdvdfs
            | PartitionKind::Fatx
            | PartitionKind::Minix
            | PartitionKind::Minifs
            | PartitionKind::Romfs
            | PartitionKind::Ubi
            | PartitionKind::ApfsContainer
            | PartitionKind::HfsPlus
            | PartitionKind::HfsX
            | PartitionKind::Lvm
            | PartitionKind::Ntfs
            | PartitionKind::Refs
            | PartitionKind::Ufs
            | PartitionKind::Xfs
            | PartitionKind::Zfs
    )
}

/// Size of the source volume for `volume_key`, used to detect an index that
/// no longer matches the underlying image. `"part:N"` resolves to the
/// partition byte length; everything else (docker / folder `"root"`) falls
/// back to the whole-image length.
pub fn volume_size_for_key(image: &EvidenceSession, volume_key: &str) -> u64 {
    if let Some(size) = image.native_volume_size(volume_key) {
        return size;
    }
    if let Some(part_id) = volume_key.strip_prefix("part:") {
        if let Ok(part_id) = part_id.parse::<u8>() {
            if let Some(partition) = image.partitions.iter().find(|p| p.id == part_id) {
                return partition.length_lba * image.sector_size as u64;
            }
        }
    }
    image.len()
}

/// Size of the source volume a walk of `volume_key` reads: of the plaintext
/// or firmware view when the volume has one. Recorded with an index and
/// compared with [`volume_size_for_key`] of the loaded image to tell whether
/// the index still describes it.
pub fn source_volume_size(image: &Arc<EvidenceSession>, volume_key: &str) -> u64 {
    volume_size_for_key(image.filesystem_session(volume_key), volume_key)
}

/// Deletes a partially written output file when dropped, unless [`keep`] was
/// called after the write finished successfully. Declare it *before* the
/// `File` so that the handle is closed (required on Windows) before the
/// delete runs.
///
/// [`keep`]: PartialOutput::keep
pub(crate) struct PartialOutput<'p> {
    path: &'p Path,
    keep: bool,
}

impl<'p> PartialOutput<'p> {
    pub(crate) fn new(path: &'p Path) -> Self {
        Self { path, keep: false }
    }

    pub(crate) fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for PartialOutput<'_> {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        match std::fs::remove_file(self.path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(
                "snapshot: removing partial output {} failed: {err}",
                self.path.display()
            ),
        }
    }
}

mod build;
pub use build::walk_volume;
mod listing;
mod ntfs_tree;
#[cfg(test)]
use ntfs_tree::*;

/// Walked rows as listings, for comparing a walk with the live tree.
#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::sync::Arc;

    use tokio_util::sync::CancellationToken;

    use super::{walk_volume, SnapshotEntry, WalkOutcome};
    use crate::core::filesystem::evidence_session::EvidenceSession;
    use crate::core::filesystem::tree::fs_tree::FsNode;

    /// The rows of a walk, grouped by the parent each was listed under.
    #[derive(Debug)]
    pub(crate) struct WalkedListings {
        pub(crate) entries: Vec<SnapshotEntry>,
        by_parent: HashMap<String, Vec<usize>>,
    }

    impl WalkedListings {
        /// The nodes listed under `parent_id`, in walk order; `None` when the
        /// walk listed nothing under it (an empty directory, or one it never
        /// reached).
        pub(crate) fn children(&self, parent_id: &str) -> Option<Vec<FsNode>> {
            let rows = self.by_parent.get(parent_id)?;
            Some(
                rows.iter()
                    .map(|&row| self.entries[row].node.clone())
                    .collect(),
            )
        }

        /// Whether the walk listed a row under `parent_id`.
        pub(crate) fn covers(&self, parent_id: &str) -> bool {
            self.by_parent.contains_key(parent_id)
        }
    }

    /// The rows a walk handed over, as listings.
    pub(crate) fn walked_listings(entries: Vec<SnapshotEntry>) -> WalkedListings {
        let mut by_parent: HashMap<String, Vec<usize>> = HashMap::new();
        for (row, entry) in entries.iter().enumerate() {
            by_parent.entry(entry.parent.clone()).or_default().push(row);
        }
        WalkedListings { entries, by_parent }
    }

    /// Walks `volume_key`, stopping at `max_entries` rows: the listings the
    /// walk hands over, and what it reported.
    pub(crate) fn walk(
        image: &Arc<EvidenceSession>,
        volume_key: &str,
        max_entries: usize,
    ) -> anyhow::Result<(WalkedListings, WalkOutcome)> {
        let mut rows: Vec<SnapshotEntry> = Vec::new();
        let outcome = walk_volume(
            image,
            volume_key,
            &mut rows,
            max_entries,
            &CancellationToken::new(),
            &mut |_| {},
        )?;
        Ok((walked_listings(rows), outcome))
    }
}

#[cfg(test)]
mod tests;
