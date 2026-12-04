//! Walking a volume: every file and directory, handed to a [`RowSink`].
use super::listing::with_listings;
use super::ntfs_tree::walk_ntfs_volume;
use super::*;
use crate::core::common::error::Failure;
use crate::core::filesystem::evidence_session::EvidenceSession;

/// A member device's filesystem is indexed through its first member, a
/// logical volume through the partition that holds it.
fn ensure_walkable(image: &Arc<EvidenceSession>, volume_key: &str) -> anyhow::Result<()> {
    crate::core::filesystem::tree::fs_tree::ensure_not_member_device(image, volume_key)?;
    if let Some(partition) = logical_volume_partition(volume_key) {
        anyhow::bail!(Failure::invalid_input(format!(
            "逻辑卷 {volume_key} 随所在分区 {partition} 建立索引"
        )));
    }
    Ok(())
}

/// A specialised walk failed part-way: the generic walk starts over, from an
/// empty sink.
fn fall_back(
    sink: &mut dyn RowSink,
    volume_key: &str,
    filesystem: &str,
    error: &anyhow::Error,
) -> anyhow::Result<()> {
    tracing::warn!(
        "snapshot: {filesystem} fast path failed for {volume_key} ({error}); \
         falling back to generic walk"
    );
    sink.restart()
}

/// Walks the whole tree below `volume_key` and hands every row to `sink`.
///
/// The walk drives `children_for_image` exactly as the live tree does, so
/// every recorded node id round-trips. Deleted entries are recorded as leaves
/// but not descended into — recovered ids don't round-trip back through the
/// dispatcher (same rule as `fs_tree::export_dir`).
///
/// A live directory that cannot be listed does not end the walk: the outcome
/// names it, as it names the ones a truncated walk did not list.
///
/// Cancellation is polled between siblings and ends the walk with an error.
/// `on_progress` is called with the running entry count every
/// [`PROGRESS_EVERY`] entries; the caller throttles any event it emits.
pub fn walk_volume(
    image: &Arc<EvidenceSession>,
    volume_key: &str,
    sink: &mut dyn RowSink,
    max_entries: usize,
    cancel: &CancellationToken,
    on_progress: &mut dyn FnMut(u64),
) -> anyhow::Result<WalkOutcome> {
    ensure_walkable(image, volume_key)?;
    let image = image.filesystem_session(volume_key);

    // NTFS volumes take a dedicated fast path: one sequential `$MFT` scan plus
    // an in-memory tree rebuild from `$FILE_NAME` parent references, instead of
    // the generic per-directory walk below (which re-opens the volume and
    // re-reads the 128 KiB `$UpCase` table on every directory — minutes on a
    // large E01). Non-NTFS keys, and NTFS volumes that fail to open, fall
    // through to the generic walker.
    if let Some(opened) = open_ntfs_volume_for_key(image, volume_key) {
        match opened {
            Ok(volume) => {
                return walk_ntfs_volume(
                    &volume,
                    volume_key,
                    sink,
                    max_entries,
                    cancel,
                    on_progress,
                );
            }
            Err(err) => {
                tracing::warn!(
                    "snapshot: NTFS fast path unavailable for {volume_key} ({err}); \
                     falling back to generic walk"
                );
            }
        }
    }

    // APFS containers get the same treatment: per volume, one streaming pass
    // over the catalog B-tree (OMAP preloaded) plus an in-memory tree rebuild,
    // instead of the generic walk that pays a root-to-leaf path resolution per
    // directory and a B-tree descent per child for the inode join — hours on
    // a large E01. Cancellation propagates; any other failure falls back to
    // the generic walker below.
    if crate::core::catalog::snapshot::volume_snapshot_apfs::apfs_container_for_key(
        image, volume_key,
    )
    .is_some()
    {
        match crate::core::catalog::snapshot::volume_snapshot_apfs::walk_apfs_volume(
            image,
            volume_key,
            sink,
            max_entries,
            cancel,
            on_progress,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(err) if cancel.is_cancelled() => return Err(err),
            Err(err) => fall_back(sink, volume_key, "APFS", &err)?,
        }
    }

    // Btrfs partitions likewise: the volume is opened once and each reachable
    // subvolume gets a single streaming FS-tree pass (inode items + dir
    // entries in one scan), instead of the generic walk that re-opens the
    // volume (superblock + chunk tree + whole root tree) per directory and
    // pays a B-tree descent per child for the inode join. Cancellation
    // propagates; any other failure falls back to the generic walker below.
    if crate::core::catalog::snapshot::volume_snapshot_btrfs::btrfs_partition_for_key(
        image, volume_key,
    )
    .is_some()
    {
        match crate::core::catalog::snapshot::volume_snapshot_btrfs::walk_btrfs_volume(
            image,
            volume_key,
            sink,
            max_entries,
            cancel,
            on_progress,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(err) if cancel.is_cancelled() => return Err(err),
            Err(err) => fall_back(sink, volume_key, "btrfs", &err)?,
        }
    }

    // ReFS uses its Rust object table and one visit per directory, then rebuilds
    // the path tree and saved-stream rows. Cancellation propagates.
    if crate::core::catalog::snapshot::volume_snapshot_refs::refs_fast_path_available(
        image, volume_key,
    ) {
        match crate::core::catalog::snapshot::volume_snapshot_refs::walk_refs_volume(
            image,
            volume_key,
            sink,
            max_entries,
            cancel,
            on_progress,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(err) if cancel.is_cancelled() => return Err(err),
            Err(err) => fall_back(sink, volume_key, "ReFS", &err)?,
        }
    }

    with_listings(image, volume_key, |list| {
        walk_directories(volume_key, list, sink, max_entries, cancel, on_progress)
    })
}

/// The generic walk: one listing per directory, as `list` returns them.
fn walk_directories(
    volume_key: &str,
    list: &mut dyn FnMut(&str) -> anyhow::Result<Vec<FsNode>>,
    sink: &mut dyn RowSink,
    max_entries: usize,
    cancel: &CancellationToken,
    on_progress: &mut dyn FnMut(u64),
) -> anyhow::Result<WalkOutcome> {
    // Explicit-stack DFS: each item is a directory to expand, paired with the
    // path that leads to it. Seeded with the volume root.
    let mut stack: Vec<(String, String)> = vec![(volume_key.to_string(), String::new())];
    let mut outcome = WalkOutcome::default();
    // Guard against directory cycles (corrupt parent refs, hard-linked dirs):
    // never expand the same node id twice. Seeded with the root.
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(volume_key.to_string());

    'walk: while let Some((parent_id, parent_path)) = stack.pop() {
        if cancel.is_cancelled() {
            anyhow::bail!(Failure::cancelled("snapshot build cancelled"));
        }
        let children = match list(&parent_id) {
            Ok(children) => children,
            Err(err) => {
                // A single unreadable subtree shouldn't abort the whole
                // walk: the outcome names it.
                tracing::warn!("snapshot: list {parent_id} failed: {err:#}");
                outcome.unreadable.push(UnreadableDirectory {
                    volume_key: volume_key.to_string(),
                    path: parent_path,
                    node_id: parent_id,
                    error: format!("{err:#}"),
                });
                continue;
            }
        };
        // The rows of a listing share their parent and the space of their path.
        let mut parent = parent_id;
        let mut path = String::new();
        for child in children {
            if outcome.entry_count as usize >= max_entries {
                outcome.truncated = true;
                outcome.unlisted.push(parent);
                outcome.unlisted.extend(stack.into_iter().map(|(id, _)| id));
                break 'walk;
            }
            path.clear();
            path.push_str(&parent_path);
            path.push('/');
            path.push_str(&child.name);
            let line = SnapshotEntry {
                parent,
                node: child,
                path,
            };
            sink.push(&line)?;
            outcome.entry_count += 1;
            if outcome.entry_count.is_multiple_of(PROGRESS_EVERY) {
                on_progress(outcome.entry_count);
            }
            let SnapshotEntry { node, .. } = &line;
            if node.kind == NodeKind::Dir && !node.deleted && visited.insert(node.id.clone()) {
                stack.push((node.id.clone(), line.path.clone()));
            }
            (parent, path) = (line.parent, line.path);
        }
    }

    on_progress(outcome.entry_count);
    Ok(outcome)
}
