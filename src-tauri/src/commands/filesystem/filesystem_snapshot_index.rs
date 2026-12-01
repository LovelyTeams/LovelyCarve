//! Shared helpers for serving filesystem browsing commands from volume index
//! files: the active case's published indexes, or the caseless session
//! indexes. Both are standalone read-only files, opened for each query
//! (`core::catalog::volume_index`).

use std::collections::HashMap;
use std::path::PathBuf;

use crate::core::casework::case::CaseState;
use crate::core::catalog::snapshot::volume_snapshot::volume_size_for_key;
use crate::core::catalog::volume_index::{self, IndexReader};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::FsNode;
use crate::state::AppState;

/// One volume index a browsing query can be served from.
#[derive(Clone, Debug)]
pub(crate) struct SnapshotIndexTarget {
    pub(crate) index: PathBuf,
    pub(crate) volume_key: String,
    pub(crate) vol_id: i64,
}

impl SnapshotIndexTarget {
    /// Opens the index for one query.
    pub(crate) fn open(&self) -> anyhow::Result<IndexReader> {
        volume_index::open(&self.index)
    }
}

/// Which published volumes may serve a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexCoverage {
    /// Any indexed volume, including walks cut short by the entry cap.
    Any,
    /// Only complete walks (全显 must not silently miss files).
    Complete,
}

/// The active case's index targets for `image_id`, or `None` without a case.
pub(crate) async fn case_index_targets_of(
    state: &AppState,
    image: &EvidenceSession,
    image_id: &str,
    coverage: IndexCoverage,
) -> Option<Vec<SnapshotIndexTarget>> {
    let active = state.active_case.lock().await;
    let case = active.as_ref()?;
    Some(case_index_targets(case, image, image_id, coverage))
}

/// Published volume indexes of `image_id` whose source volume still matches
/// the loaded image.
pub(crate) fn case_index_targets(
    case: &CaseState,
    image: &EvidenceSession,
    image_id: &str,
    coverage: IndexCoverage,
) -> Vec<SnapshotIndexTarget> {
    case.volumes()
        .iter()
        .filter(|record| {
            record.image_id == image_id
                && (coverage == IndexCoverage::Any || !record.truncated)
                && if let Some(roots) = image.indexed_roots() {
                    record.index_is_current()
                        && roots.iter().any(|root| root.id == record.volume_key)
                } else {
                    record.source_size == volume_size_for_key(image, &record.volume_key)
                }
        })
        .filter_map(|record| {
            Some(SnapshotIndexTarget {
                index: case.index_path(record)?,
                volume_key: record.volume_key.clone(),
                vol_id: record.vol_id,
            })
        })
        .collect()
}

/// Caseless session index targets of `image_id`; empty while a case is open.
pub(crate) async fn session_index_targets(
    state: &AppState,
    image: &EvidenceSession,
    image_id: &str,
    coverage: IndexCoverage,
) -> Vec<SnapshotIndexTarget> {
    if state.active_case.lock().await.is_some() {
        return Vec::new();
    }
    let sessions = state.session_snapshots.lock().await;
    sessions
        .iter()
        .filter_map(|(volume, snapshot)| {
            if volume.image != image_id
                || snapshot.source_volume_size != volume_size_for_key(image, &snapshot.volume_key)
                || (coverage == IndexCoverage::Complete && snapshot.truncated)
            {
                return None;
            }
            snapshot
                .index
                .as_ref()
                .filter(|index| index.path.is_file())
                .map(|index| SnapshotIndexTarget {
                    index: index.path.clone(),
                    volume_key: snapshot.volume_key.clone(),
                    vol_id: index.vol_id,
                })
        })
        .collect()
}

/// The case targets when a case is open, otherwise the session targets.
pub(crate) async fn index_targets(
    state: &AppState,
    image: &EvidenceSession,
    image_id: &str,
    coverage: IndexCoverage,
) -> Vec<SnapshotIndexTarget> {
    match case_index_targets_of(state, image, image_id, coverage).await {
        Some(targets) => targets,
        None => session_index_targets(state, image, image_id, coverage).await,
    }
}

pub(crate) fn query_snapshot_index_children(
    targets: &[SnapshotIndexTarget],
    parent_id: &str,
) -> anyhow::Result<Option<Vec<FsNode>>> {
    for target in targets {
        if let Some(nodes) = volume_index::children(&target.open()?, parent_id)? {
            return Ok(Some(nodes));
        }
    }
    Ok(None)
}

pub(crate) fn query_snapshot_index_child_counts(
    targets: &[SnapshotIndexTarget],
    parent_ids: &[String],
) -> anyhow::Result<HashMap<String, u64>> {
    let mut counts = HashMap::with_capacity(parent_ids.len());
    for target in targets {
        let indexed = volume_index::child_counts(&target.open()?, parent_ids)?;
        for parent_id in parent_ids {
            if counts.contains_key(parent_id) {
                continue;
            }
            let lookup_key = volume_index::parent_key(parent_id);
            if let Some(count) = indexed.get(lookup_key) {
                counts.insert(parent_id.clone(), count.count);
            }
        }
    }
    Ok(counts)
}

/// Subtree emptiness per directory; the first index that can judge a
/// directory decides it. Each index is opened once for the whole batch.
pub(crate) fn query_snapshot_index_subtree_empties(
    targets: &[SnapshotIndexTarget],
    parent_ids: &[String],
) -> anyhow::Result<HashMap<String, bool>> {
    let mut empties = HashMap::with_capacity(parent_ids.len());
    let mut pending = parent_ids.to_vec();
    for target in targets {
        if pending.is_empty() {
            break;
        }
        for (parent_id, has_file) in volume_index::subtree_has_files(&target.open()?, &pending)? {
            empties.insert(parent_id, !has_file);
        }
        pending.retain(|parent_id| !empties.contains_key(parent_id));
    }
    Ok(empties)
}
