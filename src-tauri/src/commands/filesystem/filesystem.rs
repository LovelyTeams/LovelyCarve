//! Filesystem-tree IPC: directory browsing and snapshot-index assisted
//! child queries across every detected filesystem.

use crate::core::common::ids::{ImageId, NodeId};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crate::host::State;
use serde::Serialize;

use crate::commands::filesystem::filesystem_page::{
    fs_node_page_from_filedb, fs_node_page_from_sorted_nodes, FsNodePage,
};
use crate::commands::filesystem::filesystem_snapshot_index::{
    case_index_targets, index_targets, offline_listing_error, query_snapshot_index_child_counts,
    query_snapshot_index_children, IndexCoverage, SnapshotIndexTarget,
};
use crate::core::catalog::volume_index;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{self, FsNode};
use crate::core::filesystem::volumes::apfs::has_live_apfs_roots;
use crate::state::AppState;
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

pub use crate::commands::filesystem::filesystem_journal::{
    fs_ext4_journal, fs_ext4_journal_blocks_page, fs_usn_journal, fs_usn_journal_page,
    Ext4JournalBlocksPage, UsnJournalPage,
};

/// Lists `parent_id` from the evidence itself; `targets` are the indexes that
/// do not cover it.
fn list_live(
    image: &Arc<EvidenceSession>,
    targets: &[SnapshotIndexTarget],
    parent_id: &str,
) -> Result<Vec<FsNode>, AppError> {
    if image.is_index_only() {
        if let Some(error) = offline_listing_error(targets, parent_id)? {
            return Err(error);
        }
    }
    fs_tree::children_for_image(image, parent_id).map_err(AppError::from)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_children(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_id: NodeId,
) -> Result<Vec<FsNode>, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    if has_live_apfs_roots(&image, &parent_id) {
        return tokio::task::spawn_blocking(move || {
            fs_tree::children_for_image(&image, &parent_id).map_err(AppError::from)
        })
        .await
        .map_err(|error| AppError::task_panicked("fs_children APFS roots", error))?;
    }
    // Volume index fast path: the case's published indexes, or the caseless
    // session indexes.
    let targets = index_targets(&state, &image, &image_id, IndexCoverage::Any).await;
    if !targets.is_empty() {
        let parent_id_for_index = parent_id.clone();
        let targets = targets.clone();
        let indexed = tokio::task::spawn_blocking(move || {
            query_snapshot_index_children(&targets, &parent_id_for_index)
        })
        .await;
        match indexed {
            Ok(Ok(Some(nodes))) => {
                tracing::debug!(
                    "fs_children index-hit image={image_id} parent={parent_id} nodes={}",
                    nodes.len()
                );
                return Ok(nodes);
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                tracing::warn!("fs_children index err image={image_id} parent={parent_id}: {err}");
            }
            Err(join_err) => {
                tracing::warn!(
                    "fs_children index task crashed image={image_id} parent={parent_id}: {join_err}"
                );
            }
        }
    }
    // No index covers this parent (none built yet, a directory beyond a
    // truncation cap, a deleted directory, one the walk could not read): list
    // it live.
    let parent_for_log = parent_id.clone();
    let started = std::time::Instant::now();
    tracing::debug!("fs_children begin image={image_id} parent={parent_for_log}");
    // children_for_image can issue real disk I/O the first time a partition
    // is opened (volume headers, MFT bootstrap, ext4 superblock). Keep that
    // off the tokio worker so other IPCs stay responsive — and so a slow
    // physical-disk read doesn't make the whole UI feel unresponsive.
    let result = tokio::task::spawn_blocking(move || list_live(&image, &targets, &parent_id))
        .await
        .map_err(|err| AppError::task_panicked("fs_children", err))?;
    match &result {
        Ok(nodes) => tracing::debug!(
            "fs_children done image={image_id} parent={parent_for_log} elapsed={:.3?} nodes={}",
            started.elapsed(),
            nodes.len()
        ),
        Err(err) => tracing::warn!(
            "fs_children err image={image_id} parent={parent_for_log} elapsed={:.3?} err={}",
            started.elapsed(),
            err.message
        ),
    }
    result
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_children_page(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_id: NodeId,
    cursor: Option<String>,
    page_size: Option<usize>,
    query: Option<crate::core::catalog::directory_query::DirectoryQuery>,
) -> Result<FsNodePage, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    if let Some(query) = query {
        return crate::commands::filesystem::filesystem_directory::page(
            state, image_id, parent_id, query, cursor, page_size,
        )
        .await
        .map(fs_node_page_from_filedb);
    }
    if has_live_apfs_roots(&image, &parent_id) {
        let nodes = fs_children(state, image_id, parent_id).await?;
        return fs_node_page_from_sorted_nodes(nodes, cursor.as_deref(), page_size);
    }
    // Volume index fast path. This avoids cloning and sorting a whole
    // in-memory directory vector just to return one page. A miss falls through
    // to the live path.
    let targets = index_targets(&state, &image, &image_id, IndexCoverage::Any).await;
    if !targets.is_empty() {
        let parent_id_for_index = parent_id.clone();
        let cursor_for_index = cursor.clone();
        let targets = targets.clone();
        let indexed = tokio::task::spawn_blocking(move || {
            for target in targets {
                let index = target.open()?;
                if let Some(page) = volume_index::children_page(
                    &index,
                    &parent_id_for_index,
                    cursor_for_index.as_deref(),
                    page_size,
                )? {
                    return Ok(Some(page));
                }
            }
            anyhow::Ok(None)
        })
        .await;
        match indexed {
            Ok(Ok(Some(page))) => {
                tracing::debug!(
                    "fs_children_page index-hit image={image_id} parent={parent_id} items={} next_cursor={}",
                    page.items.len(),
                    page.next_cursor.is_some(),
                );
                return Ok(fs_node_page_from_filedb(page));
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    "fs_children_page index err image={image_id} parent={parent_id}: {err}"
                );
            }
            Err(join_err) => {
                tracing::warn!(
                    "fs_children_page index task crashed image={image_id} parent={parent_id}: {join_err}"
                );
            }
        }
    }

    let parent_for_log = parent_id.clone();
    let started = Instant::now();
    tracing::debug!("fs_children_page begin image={image_id} parent={parent_for_log}");
    let result = tokio::task::spawn_blocking(move || {
        let nodes = list_live(&image, &targets, &parent_id)?;
        fs_node_page_from_sorted_nodes(nodes, cursor.as_deref(), page_size)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_children_page", err))?;
    match &result {
        Ok(page) => tracing::debug!(
            "fs_children_page done image={image_id} parent={parent_for_log} elapsed={:.3?} items={} next_cursor={}",
            started.elapsed(),
            page.items.len(),
            page.next_cursor.is_some(),
        ),
        Err(err) => tracing::warn!(
            "fs_children_page err image={image_id} parent={parent_for_log} elapsed={:.3?} err={}",
            started.elapsed(),
            err.message
        ),
    }
    result
}

/// Batch directory child-counts served from the volume indexes (the active
/// case's, or the caseless session's).
///
/// For each `parent_id` an index walked, returns the exact number of children
/// recorded for it (no node is read, no filesystem I/O). Parents no index
/// covers — still building, or beyond a truncation cap — are simply omitted
/// from the map, so the frontend can fall back to a bounded live probe only
/// for those. This collapses the per-directory count fan-out (one `fs_children`
/// per subdir) into a single call whenever an index exists.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_child_counts(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_ids: Vec<NodeId>,
) -> Result<HashMap<String, u64>, AppError> {
    // The counts are keyed by plain node ids, as the indexes store them.
    let parent_ids: Vec<String> = parent_ids.into_iter().map(String::from).collect();
    let image = {
        let images = state.images.lock().await;
        images.get(&image_id).cloned()
    };
    let Some(image) = image else {
        return Ok(HashMap::new());
    };
    let targets = index_targets(&state, &image, &image_id, IndexCoverage::Any).await;
    if targets.is_empty() || parent_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let indexed_counts = tokio::task::spawn_blocking(move || {
        query_snapshot_index_child_counts(&targets, &parent_ids)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_child_counts index", err))?;
    Ok(indexed_counts.unwrap_or_else(|err| {
        tracing::warn!("fs_child_counts index err image={image_id}: {err}");
        HashMap::new()
    }))
}

/// Batch "is this directory's subtree empty of files?" served from the volume
/// indexes (the active case's, or the caseless session's).
///
/// For each `parent_id` an index can decide, returns whether its subtree
/// holds nothing but (recursively) empty directories: `true` = empty of files
/// (the directory tree's "hide empty directories" filter removes it), `false` =
/// a real file exists somewhere beneath it. Parents no index can decide —
/// still building, or beyond a truncation cap — are omitted, so the frontend
/// falls back to its direct child-count signal for those. Reads indexes only
/// (no filesystem I/O).
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_subtree_empty_dirs(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_ids: Vec<NodeId>,
) -> Result<HashMap<String, bool>, AppError> {
    // The answers are keyed by plain node ids, as the indexes store them.
    let parent_ids: Vec<String> = parent_ids.into_iter().map(String::from).collect();
    crate::commands::filesystem::filesystem_directory::subtree_empty_dirs(
        &state, &image_id, parent_ids,
    )
    .await
}

// ── Node location for global-search jumps and jump2Page ──

/// One ancestor frame in the path from the root to the target's directory, using the same shape as
/// a file-list dirStack frame.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FsLocateNode {
    pub id: String,
    pub name: String,
    pub kind: String,
}

/// `fs_node_locate` returns a root-relative ancestor chain in `frames`. For a file target,
/// `file_id` identifies the file and the chain stops at its parent. For a directory target,
/// `file_id` is None and the target is the final frame.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FsLocateResult {
    pub node_id: String,
    pub volume_key: String,
    pub frames: Vec<FsLocateNode>,
    pub file_id: Option<String>,
}

/// Resolve a node to a navigable ancestor chain so the file page can locate it in the tree. Follow
/// parent IDs in the file's volume index. Derive partition, unallocated, system-area, and disk-gap
/// virtual nodes from their ID prefixes. Missing index rows return an error so the frontend can
/// show a notice without navigating.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_node_locate(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<FsLocateResult, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let targets = {
        let active = state.active_case.lock().await;
        let case = active
            .as_ref()
            .ok_or_else(|| AppError::invalid_input("定位节点需要先打开案件"))?;
        case_index_targets(case, &image, &image_id, IndexCoverage::Any)
    };
    let image_for_locate = Arc::clone(&image);
    let locate_node_id = node_id.clone();
    tokio::task::spawn_blocking(move || locate_node(&image_for_locate, &targets, &locate_node_id))
        .await
        .map_err(|err| AppError::task_panicked("fs_node_locate", err))?
        .map_err(|err| AppError::not_found(format!("无法定位节点 {node_id}：{err:#}")))
}

/// Blocking implementation of node location.
fn locate_node(
    image: &Arc<EvidenceSession>,
    targets: &[SnapshotIndexTarget],
    node_id: &str,
) -> anyhow::Result<FsLocateResult> {
    let root_frame = || FsLocateNode {
        id: "root".to_string(),
        name: "/".to_string(),
        kind: "dir".to_string(),
    };
    let partition_frame = |partition_id: u8| -> Option<FsLocateNode> {
        let partition = image
            .partitions
            .iter()
            .find(|partition| partition.id == partition_id)?;
        Some(FsLocateNode {
            id: format!("part:{partition_id}"),
            name: fs_tree::partition_node(image, partition).name,
            kind: "dir".to_string(),
        })
    };

    // Virtual node families encode the parent in the ID prefix.
    if let Some(rest) = node_id
        .strip_prefix("unalloc:part:")
        .and_then(|rest| rest.split(':').next())
    {
        if let Ok(partition_id) = rest.parse::<u8>() {
            let mut frames = vec![root_frame()];
            if let Some(frame) = partition_frame(partition_id) {
                frames.push(frame);
            }
            return Ok(FsLocateResult {
                node_id: node_id.to_string(),
                volume_key: format!("part:{partition_id}"),
                frames,
                file_id: Some(node_id.to_string()),
            });
        }
    }
    if let Some(rest) = node_id
        .strip_prefix("sysfile:part:")
        .and_then(|rest| rest.split(':').next())
    {
        if let Ok(partition_id) = rest.parse::<u8>() {
            let mut frames = vec![root_frame()];
            if let Some(frame) = partition_frame(partition_id) {
                frames.push(frame);
            }
            return Ok(FsLocateResult {
                node_id: node_id.to_string(),
                volume_key: format!("part:{partition_id}"),
                frames,
                file_id: Some(node_id.to_string()),
            });
        }
    }
    if node_id.starts_with("diskgap:") {
        return Ok(FsLocateResult {
            node_id: node_id.to_string(),
            volume_key: String::new(),
            frames: vec![root_frame()],
            file_id: Some(node_id.to_string()),
        });
    }
    if let Some(rest) = node_id
        .strip_prefix("part:")
        .or_else(|| node_id.strip_prefix("unsupported:"))
        .and_then(|rest| rest.split(':').next())
    {
        if let Ok(partition_id) = rest.parse::<u8>() {
            let mut frames = vec![root_frame()];
            if let Some(frame) = partition_frame(partition_id) {
                frames.push(frame);
            }
            return Ok(FsLocateResult {
                node_id: node_id.to_string(),
                volume_key: format!("part:{partition_id}"),
                frames,
                file_id: None,
            });
        }
    }

    // Follow parent IDs from the target row through its volume index to the top of the chain. The
    // top row's parent is a partition or root node outside the index.
    let mut located = None;
    for target in targets {
        let index = target.open()?;
        if let Some(row) = volume_index::node_row(&index, node_id)? {
            located = Some((target, index, row));
            break;
        }
    }
    let Some((target, index, row)) = located else {
        anyhow::bail!("节点不在文件索引中");
    };
    let volume_key = target.volume_key.clone();
    let is_dir = row.kind == "dir";
    let mut top_parent = row.pid.clone();
    let mut chain = vec![FsLocateNode {
        id: row.nid,
        name: row.name,
        kind: row.kind,
    }];
    for _ in 0..64 {
        let Some(parent) = volume_index::node_row(&index, &top_parent)? else {
            break;
        };
        chain.push(FsLocateNode {
            id: parent.nid,
            name: parent.name,
            kind: parent.kind,
        });
        top_parent = parent.pid;
    }
    // Keep a directory target in the chain with file_id=None. Drop the final frame for a file
    // target.
    let mut frames = vec![root_frame()];
    // Append the parent at the top if it is a partition frame (`part:N` or `unsupported:N`). Skip a
    // missing parent or `root`.
    if let Some(partition_id) = top_parent
        .strip_prefix("part:")
        .or_else(|| top_parent.strip_prefix("unsupported:"))
        .and_then(|id| id.parse::<u8>().ok())
    {
        if let Some(frame) = partition_frame(partition_id) {
            frames.push(frame);
        }
    }
    chain.reverse();
    if is_dir {
        frames.extend(chain);
        return Ok(FsLocateResult {
            node_id: node_id.to_string(),
            volume_key,
            frames,
            file_id: None,
        });
    }
    let file_frame = chain.pop().unwrap_or_else(|| FsLocateNode {
        id: node_id.to_string(),
        name: String::new(),
        kind: "file".to_string(),
    });
    frames.extend(chain);
    Ok(FsLocateResult {
        node_id: node_id.to_string(),
        volume_key,
        frames,
        file_id: Some(file_frame.id),
    })
}

#[cfg(test)]
#[path = "filesystem_location_tests.rs"]
mod location_tests;
#[cfg(test)]
#[path = "filesystem_unreadable_tests.rs"]
mod unreadable_tests;
