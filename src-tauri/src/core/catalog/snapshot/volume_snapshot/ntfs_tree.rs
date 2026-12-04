//! Walking an NTFS volume: one scan of its whole `$MFT`, and the directory tree
//! rebuilt in memory from the parent references of the names it holds.

use std::cmp::Ordering;

use rayon::slice::ParallelSliceMut;

use super::*;
use crate::core::common::error::Failure;
use crate::core::filesystem::volumes::ntfs::{NodeIdWriter, NtfsSource};

/// NTFS fast path of [`walk_volume`]: scan the whole `$MFT` once, then
/// rebuild the directory tree in memory from `$FILE_NAME` parent references
/// via [`emit_tree`]. See [`NtfsVolume::scan_tree_edges`].
pub(super) fn walk_ntfs_volume(
    volume: &NtfsVolume<'_>,
    volume_key: &str,
    sink: &mut dyn RowSink,
    max_entries: usize,
    cancel: &CancellationToken,
    on_progress: &mut dyn FnMut(u64),
) -> anyhow::Result<WalkOutcome> {
    let (edges, ads_streams, scan_truncated) =
        volume.scan_tree_edges(max_entries, cancel, on_progress)?;
    let (mut outcome, lost) = emit_tree(
        &edges,
        ads_streams,
        volume.source(),
        sink,
        max_entries,
        NTFS_ROOT_RECORD,
        scan_truncated,
        cancel,
        on_progress,
    )?;
    for directory in lost {
        let error = match volume.children(directory.record) {
            Err(err) => format!("{err:#}"),
            Ok(_) => format!(
                "NTFS file record {} is not a live directory, but {} live entries name it as theirs",
                directory.record, directory.live_entries
            ),
        };
        tracing::warn!("snapshot: lost directory {}: {error}", directory.node_id);
        outcome.unreadable.push(UnreadableDirectory {
            volume_key: volume_key.to_string(),
            path: String::new(),
            node_id: directory.node_id,
            error,
        });
    }
    Ok(outcome)
}

/// The NTFS root directory's MFT record number. Children of this record are
/// filed under the volume root key (`"part:N"` / `"lvm:N:M"`) rather than an
/// `ntfs:…` node id, matching what a live root listing returns.
const NTFS_ROOT_RECORD: u64 = 5;

/// A directory the tree does not reach although live entries name it as their
/// parent: its own record is damaged, or says it is no live directory. Those
/// entries, and everything below them, have no place in the tree.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LostDirectory {
    pub(super) record: u64,
    pub(super) node_id: String,
    pub(super) live_entries: usize,
}

/// The edges of a scan as directory listings: those of one directory lie
/// together, directories first, then by case-insensitive name (the order of a
/// live listing).
struct Listings<'e> {
    edges: &'e [NtfsTreeEdge],
    /// Places in `edges`.
    order: Vec<u32>,
    /// Every parent record and where in `order` its listing starts.
    parents: Vec<(u64, usize)>,
}

impl<'e> Listings<'e> {
    fn new(edges: &'e [NtfsTreeEdge]) -> Self {
        let mut order: Vec<u32> = (0..edges.len() as u32).collect();
        order.par_sort_unstable_by(|&left, &right| {
            let (first, second) = (&edges[left as usize], &edges[right as usize]);
            let rank =
                |edge: &NtfsTreeEdge| (edge.parent_record_number, edge.kind != NodeKind::Dir);
            rank(first)
                .cmp(&rank(second))
                .then_with(|| compare_lowercase(&first.name, &second.name))
                .then(left.cmp(&right))
        });
        let mut parents: Vec<(u64, usize)> = Vec::new();
        for (place, &index) in order.iter().enumerate() {
            let parent = edges[index as usize].parent_record_number;
            if parents.last().is_none_or(|&(last, _)| last != parent) {
                parents.push((parent, place));
            }
        }
        Self {
            edges,
            order,
            parents,
        }
    }

    /// The edges listed in the directory `record`.
    fn of(&self, record: u64) -> impl Iterator<Item = &'e NtfsTreeEdge> + use<'_, 'e> {
        let range = match self
            .parents
            .binary_search_by_key(&record, |&(parent, _)| parent)
        {
            Ok(found) => {
                let end = self.parents.get(found + 1);
                self.parents[found].1..end.map_or(self.order.len(), |&(_, start)| start)
            }
            Err(_) => 0..0,
        };
        self.order[range]
            .iter()
            .map(|&index| &self.edges[index as usize])
    }

    fn live(&self, record: u64) -> impl Iterator<Item = &'e NtfsTreeEdge> + use<'_, 'e> {
        self.of(record).filter(|edge| !edge.deleted)
    }
}

/// Orders two names as `to_lowercase` of them would order.
fn compare_lowercase(left: &str, right: &str) -> Ordering {
    for (first, second) in left.bytes().zip(right.bytes()) {
        if !first.is_ascii() || !second.is_ascii() {
            // A capital sigma is the one letter whose lowercase form depends
            // on what surrounds it.
            if left.contains('Σ') || right.contains('Σ') {
                return left.to_lowercase().cmp(&right.to_lowercase());
            }
            return left
                .chars()
                .flat_map(char::to_lowercase)
                .cmp(right.chars().flat_map(char::to_lowercase));
        }
        let order = first.to_ascii_lowercase().cmp(&second.to_ascii_lowercase());
        if order.is_ne() {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

/// The lost directories among the parents the edges name, topmost ones only,
/// by record number. `reached` holds the records the tree lists.
fn lost_directories(
    listings: &Listings<'_>,
    source: NtfsSource,
    reached: &HashSet<u64>,
) -> Vec<LostDirectory> {
    let mut parents: Vec<u64> = listings
        .parents
        .iter()
        .map(|&(record, _)| record)
        .filter(|record| !reached.contains(record) && listings.live(*record).next().is_some())
        .collect();
    if parents.is_empty() {
        return Vec::new();
    }
    let nested: HashSet<u64> = parents
        .iter()
        .flat_map(|&record| listings.live(record))
        .map(|edge| edge.record_number)
        .collect();
    // Topmost first. Directories that only name each other are nested all
    // round: the lowest record of such a ring stands for it.
    parents.sort_unstable_by_key(|record| (nested.contains(record), *record));
    let mut covered: HashSet<u64> = HashSet::new();
    let mut lost = Vec::new();
    for record in parents {
        if covered.contains(&record) {
            continue;
        }
        lost.push(LostDirectory {
            record,
            node_id: source.directory_id(record),
            live_entries: listings.live(record).count(),
        });
        let mut pending = vec![record];
        while let Some(record) = pending.pop() {
            if covered.insert(record) {
                pending.extend(listings.live(record).map(|edge| edge.record_number));
            }
        }
    }
    lost
}

/// Assemble a directory tree from the [`NtfsTreeEdge`]s of a scan and hand
/// its rows to `sink`. Pure given its inputs (no NTFS access), so it is
/// unit-tested with synthetic edges.
///
/// The tree is walked depth-first from `root_record` through the [`Listings`]
/// of the edges. Deleted directories are recorded as leaves but not descended
/// into; a `visited` set guards against cycles from corrupt parent references.
/// Emission stops at `max_entries`, OR-ing in the `scan_truncated` flag carried
/// from the scan: records the scan did not get to can be entries of any
/// directory, so none counts as listed then.
///
/// `ads_streams` carries every surfaced named ADS keyed by owning MFT record.
/// Each owning file is flagged `has_snapshot = true` and one `ntfs-ads:`
/// pseudo-file row is emitted directly beneath it per stream — the NTFS analog
/// of the ReFS file-snapshot rows (see [`crate::core::catalog::snapshot::volume_snapshot_refs`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_tree(
    edges: &[NtfsTreeEdge],
    mut ads_streams: Vec<NtfsAdsStream>,
    source: NtfsSource,
    sink: &mut dyn RowSink,
    max_entries: usize,
    root_record: u64,
    scan_truncated: bool,
    cancel: &CancellationToken,
    on_progress: &mut dyn FnMut(u64),
) -> anyhow::Result<(WalkOutcome, Vec<LostDirectory>)> {
    let volume_key = source.volume_key();
    let listings = Listings::new(edges);
    sink.reserve((edges.len() + ads_streams.len()).min(max_entries));

    // Surfaced ADS by owning MFT record. A hard-linked file lists under
    // several directories; emitting the streams beneath each occurrence matches
    // how the owner itself surfaces under each path.
    ads_streams.sort_by_key(|stream| stream.record_number);
    let streams_of = |record: u64| {
        let start = ads_streams.partition_point(|stream| stream.record_number < record);
        let held = ads_streams[start..].partition_point(|stream| stream.record_number == record);
        &ads_streams[start..start + held]
    };

    // A volume has millions of rows of a dozen strings each, so they are all
    // written into the same one.
    let ids = NodeIdWriter::new(source);
    let mut row = SnapshotEntry {
        parent: String::new(),
        node: FsNode {
            id: String::new(),
            name: String::new(),
            parent_id: Some(String::new()),
            kind: NodeKind::File,
            size: 0,
            deleted: false,
            inode: None,
            timestamps: Mactb::default(),
            link_target: None,
            has_snapshot: false,
        },
        path: String::new(),
    };

    // Explicit-stack DFS from the volume root. Each item is a directory record
    // to expand, with its node id and the path that leads to it.
    let mut stack: Vec<(u64, String, String)> =
        vec![(root_record, volume_key.clone(), String::new())];
    let mut visited: HashSet<u64> = HashSet::new();
    visited.insert(root_record);
    let mut outcome = WalkOutcome {
        truncated: scan_truncated,
        ..WalkOutcome::default()
    };

    'walk: while let Some((parent_record, directory_id, parent_path)) = stack.pop() {
        if cancel.is_cancelled() {
            anyhow::bail!(Failure::cancelled("snapshot build cancelled"));
        }
        if scan_truncated {
            outcome.unlisted.push(directory_id.clone());
        }
        // The grouping key the frontend queries with is exactly the entries'
        // own parent id: the volume root key for root's children, the parent's
        // node id otherwise.
        row.parent.clone_from(&directory_id);
        row.node.parent_id = Some(directory_id.clone());
        row.path.clone_from(&parent_path);
        row.path.push('/');
        for edge in listings.of(parent_record) {
            if outcome.entry_count as usize >= max_entries {
                outcome.truncated = true;
                outcome.unlisted.push(directory_id);
                outcome
                    .unlisted
                    .extend(stack.into_iter().map(|(_, id, _)| id));
                break 'walk;
            }
            edge.write_node(&ids, &mut row.node);
            row.path.truncate(parent_path.len() + 1);
            row.path.push_str(&edge.name);
            let descend =
                edge.kind == NodeKind::Dir && !edge.deleted && visited.insert(edge.record_number);

            // Snapshot streams (named ADS) owned by this file or directory.
            // Flag the owner, then emit one pseudo-file row per stream
            // immediately after it so the streams sit directly beneath their
            // owner in the listing. Deleted owners are skipped (their streams
            // are recovery noise). The volume root carries no edge of its own,
            // so its streams are emitted separately after the walk.
            let owner_streams = if edge.deleted {
                &[]
            } else {
                streams_of(edge.record_number)
            };
            row.node.has_snapshot = !owner_streams.is_empty();
            sink.push(&row)?;
            outcome.entry_count += 1;
            if outcome.entry_count.is_multiple_of(PROGRESS_EVERY) {
                on_progress(outcome.entry_count);
            }

            // One `ntfs-ads:` pseudo-file row per surfaced named stream, filed
            // under the same query parent as the owner (so it lists in this
            // directory) and pointing back at the owning file via `parent_id`.
            // Leaf files, never descended. See `parse_ntfs_ads_id` /
            // `read_data_stream` for the read path.
            for stream in owner_streams {
                if outcome.entry_count as usize >= max_entries {
                    outcome.truncated = true;
                    outcome.unlisted.push(directory_id);
                    if descend {
                        outcome.unlisted.push(row.node.id);
                    }
                    outcome
                        .unlisted
                        .extend(stack.into_iter().map(|(_, id, _)| id));
                    break 'walk;
                }
                sink.push(&SnapshotEntry {
                    parent: directory_id.clone(),
                    path: format!("{}:{}", row.path, stream.name),
                    node: FsNode {
                        id: source.stream_id(stream.record_number, &stream.name),
                        name: format!("{}:{} (数据流)", edge.name, stream.name),
                        parent_id: Some(row.node.id.clone()),
                        kind: NodeKind::File,
                        size: stream.size,
                        deleted: false,
                        inode: row.node.inode,
                        timestamps: row.node.timestamps.clone(),
                        link_target: None,
                        has_snapshot: false,
                    },
                })?;
                outcome.entry_count += 1;
            }

            if descend {
                stack.push((edge.record_number, row.node.id.clone(), row.path.clone()));
            }
        }
    }

    // The volume root directory has no `$FILE_NAME` edge of its own, so its
    // named ADS never appear in the walk above. Emit them now as top-level
    // pseudo-rows filed under the volume root key — this is the classic hiding
    // spot (`\:secret.txt`). The id
    // encodes the root record so the read/stat path resolves the stream the
    // same way it does for a file's ADS.
    for stream in streams_of(root_record) {
        if outcome.entry_count as usize >= max_entries {
            outcome.truncated = true;
            outcome.unlisted.push(volume_key.clone());
            break;
        }
        sink.push(&SnapshotEntry {
            parent: volume_key.clone(),
            path: format!("/:{}", stream.name),
            node: FsNode {
                id: source.stream_id(root_record, &stream.name),
                // Leading `:` distinguishes a volume-root stream from an ordinary file.
                name: format!(":{} (数据流)", stream.name),
                parent_id: Some(volume_key.clone()),
                kind: NodeKind::File,
                size: stream.size,
                deleted: false,
                inode: Some(root_record),
                timestamps: Mactb::default(),
                link_target: None,
                has_snapshot: false,
            },
        })?;
        outcome.entry_count += 1;
    }

    on_progress(outcome.entry_count);
    // A cut-short scan or walk does not tell a lost parent from one it did
    // not get to.
    let lost = if outcome.truncated {
        Vec::new()
    } else {
        lost_directories(&listings, source, &visited)
    };
    Ok((outcome, lost))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_compare_as_their_lowercase_forms() {
        let names = [
            "",
            "a",
            "A",
            "ab",
            "aB",
            "a b",
            "Z",
            "z~1",
            "_",
            "[",
            "证据",
            "证据2",
            "ÄPFEL",
            "äpfel",
            "Äpfel.txt",
            "ΟΔΟΣ",
            "οδος",
            "ΟΔΟΣ2",
            "İstanbul",
            "istanbul",
            "ß",
            "SS",
            "aΣ",
            "aς",
            "ａ",
            "Ａ",
            "file-Ü",
            "file-ü",
            "file-",
            "😀",
        ];
        for left in names {
            for right in names {
                assert_eq!(
                    compare_lowercase(left, right),
                    left.to_lowercase().cmp(&right.to_lowercase()),
                    "{left:?} {right:?}"
                );
            }
        }
    }
}
