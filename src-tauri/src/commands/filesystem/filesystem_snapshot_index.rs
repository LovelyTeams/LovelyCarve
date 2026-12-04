//! Shared helpers for serving filesystem browsing commands from volume
//! indexes: the active case's published indexes, or the caseless session
//! indexes. Both are read-only files opened for each query
//! (`core::catalog::volume_index`); an index whose file could not be written
//! is served from memory instead.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::app::error::AppError;
use crate::core::casework::case::CaseState;
use crate::core::catalog::snapshot::volume_snapshot::volume_size_for_key;
use crate::core::catalog::volume_index::{self, IndexReader, VolumeIndex};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::FsNode;
use crate::state::{AppState, SessionIndex};

/// Where a volume index is read from.
#[derive(Clone)]
pub(crate) enum IndexLocation {
    /// A published or scratch index file, opened for each query.
    File(PathBuf),
    /// An index whose file could not be written.
    Memory(Arc<VolumeIndex>),
}

impl std::fmt::Debug for IndexLocation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => formatter.debug_tuple("File").field(path).finish(),
            Self::Memory(_) => formatter.write_str("Memory"),
        }
    }
}

/// One volume index a browsing query can be served from.
#[derive(Clone, Debug)]
pub(crate) struct SnapshotIndexTarget {
    pub(crate) index: IndexLocation,
    pub(crate) volume_key: String,
    pub(crate) vol_id: i64,
}

impl SnapshotIndexTarget {
    /// Opens the index for one query.
    pub(crate) fn open(&self) -> anyhow::Result<IndexReader> {
        match &self.index {
            IndexLocation::File(path) => volume_index::open(path),
            IndexLocation::Memory(index) => Ok(Arc::clone(index)),
        }
    }
}

/// Which walked volumes may serve a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexCoverage {
    /// Any indexed volume, including walks cut short by the entry cap.
    Any,
    /// Use only complete walks so flat view does not silently omit files.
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

/// The indexes of `image_id` whose source volume still matches the loaded
/// image: those kept in memory first, then the published ones. A volume with
/// both is served from memory, which is the later walk.
pub(crate) fn case_index_targets(
    case: &CaseState,
    image: &EvidenceSession,
    image_id: &str,
    coverage: IndexCoverage,
) -> Vec<SnapshotIndexTarget> {
    let offline_roots = image.indexed_roots();
    let mut targets: Vec<SnapshotIndexTarget> = Vec::new();
    // An offline session has no source volume to walk, so nothing of it is
    // ever kept in memory.
    if offline_roots.is_none() {
        for index in case.memory_indexes(image_id) {
            let identity = index.identity();
            if (coverage == IndexCoverage::Any || !index.summary().truncated)
                && identity.source_volume_size == volume_size_for_key(image, &identity.volume_key)
            {
                targets.push(SnapshotIndexTarget {
                    index: IndexLocation::Memory(Arc::clone(index)),
                    volume_key: identity.volume_key.clone(),
                    vol_id: identity.vol_id,
                });
            }
        }
        targets.sort_by(|left, right| left.volume_key.cmp(&right.volume_key));
    }
    let in_memory: HashSet<String> = targets
        .iter()
        .map(|target| target.volume_key.clone())
        .collect();
    targets.extend(
        case.volumes()
            .iter()
            .filter(|record| {
                record.image_id == image_id
                    && !in_memory.contains(&record.volume_key)
                    && (coverage == IndexCoverage::Any || !record.truncated)
                    && match offline_roots {
                        Some(roots) => roots.iter().any(|root| root.id == record.volume_key),
                        None => {
                            record.source_size == volume_size_for_key(image, &record.volume_key)
                        }
                    }
            })
            .map(|record| SnapshotIndexTarget {
                index: IndexLocation::File(case.index_path(record)),
                volume_key: record.volume_key.clone(),
                vol_id: record.vol_id,
            }),
    );
    targets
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
            let index = match &snapshot.index {
                SessionIndex::File(path) => {
                    path.is_file().then(|| IndexLocation::File(path.clone()))?
                }
                SessionIndex::Memory(index) => IndexLocation::Memory(Arc::clone(index)),
            };
            Some(SnapshotIndexTarget {
                index,
                volume_key: snapshot.volume_key.clone(),
                vol_id: snapshot.vol_id,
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
        let index = target.open()?;
        if let Some(nodes) = volume_index::children(&index, parent_id)? {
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
        let index = target.open()?;
        let indexed = volume_index::child_counts(&index, parent_ids)?;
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

/// Why an offline session cannot list a directory no index covers: what the
/// reader reported when the index was built, if it is one the walk could not
/// read.
pub(crate) fn offline_listing_error(
    targets: &[SnapshotIndexTarget],
    parent_id: &str,
) -> anyhow::Result<Option<AppError>> {
    let key = volume_index::parent_key(parent_id);
    for target in targets {
        let index = target.open()?;
        let recorded = volume_index::unreadable(&index, None)?
            .into_iter()
            .find(|directory| directory.node_id == key);
        if let Some(directory) = recorded {
            return Ok(Some(AppError::not_found(format!(
                "建立索引时读不出此目录：{}",
                directory.error
            ))));
        }
    }
    Ok(None)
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
        let index = target.open()?;
        for (parent_id, has_file) in volume_index::subtree_has_files(&index, &pending)? {
            empties.insert(parent_id, !has_file);
        }
        pending.retain(|parent_id| !empties.contains_key(parent_id));
    }
    Ok(empties)
}
