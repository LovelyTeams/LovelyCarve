//! Filtered directory pages, using the volume indexes before the live
//! fallback, and the index-backed "is this subtree empty?" lookup that the
//! "hide empty directories" filter shares with `fs_subtree_empty_dirs`.
use std::collections::{HashMap, HashSet};

use crate::host::State;
use crate::{
    core::{
        catalog::directory_query::{self, DirectoryQuery},
        catalog::volume_index::{self, NodePage},
        common::ids::{ImageId, NodeId},
    },
    state::AppState,
};
use {
    crate::app::access::loaded_image_app_error,
    crate::app::error::AppError,
    crate::commands::filesystem::filesystem_snapshot_index::{
        index_targets, query_snapshot_index_subtree_empties, IndexCoverage,
    },
};

use crate::core::filesystem::volumes::apfs::has_live_apfs_roots;

pub(crate) async fn page(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_id: NodeId,
    query: DirectoryQuery,
    cursor: Option<String>,
    page_size: Option<usize>,
) -> Result<NodePage, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let query = DirectoryQuery {
        filter: query.filter.normalized(),
        ..query
    };
    let limit =
        crate::commands::filesystem::filesystem_page::normalize_fs_node_page_size(page_size);
    let targets = if has_live_apfs_roots(&image, &parent_id) {
        Vec::new()
    } else {
        index_targets(&state, &image, &image_id, IndexCoverage::Any).await
    };
    let indexed = tokio::task::spawn_blocking({
        let parent_id = parent_id.clone();
        let query = query.clone();
        let cursor = cursor.clone();
        move || -> anyhow::Result<Option<NodePage>> {
            for target in targets {
                let index = target.open()?;
                if let Some(page) = volume_index::indexed_page(
                    &index,
                    &parent_id,
                    &query,
                    cursor.as_deref(),
                    limit,
                )? {
                    return Ok(Some(page));
                }
            }
            Ok(None)
        }
    })
    .await
    .map_err(|error| AppError::task_panicked("directory_page", error))?
    .map_err(AppError::from)?;
    if let Some(page) = indexed {
        return Ok(page);
    }
    let nodes = crate::commands::filesystem::filesystem::fs_children(
        state,
        image_id.clone(),
        parent_id.clone(),
    )
    .await?;
    let hidden_dirs: HashSet<String> = if query.hides_empty_dirs_under(&parent_id) {
        let candidates = directory_query::empty_dir_candidates(&nodes);
        subtree_empty_dirs(&state, &image_id, candidates)
            .await?
            .into_iter()
            .filter_map(|(id, empty)| empty.then_some(id))
            .collect()
    } else {
        HashSet::new()
    };
    tokio::task::spawn_blocking(move || {
        directory_query::memory_page(nodes, &query, &hidden_dirs, cursor.as_deref(), limit)
    })
    .await
    .map_err(|error| AppError::task_panicked("directory_page", error))?
    .map_err(AppError::from)
}

/// Whether each directory's subtree holds no file, from the volume indexes
/// (the active case's, or the caseless session's). Directories no index can
/// judge are omitted. Reads indexes only, never the filesystem.
pub(crate) async fn subtree_empty_dirs(
    state: &AppState,
    image_id: &ImageId,
    parent_ids: Vec<String>,
) -> Result<HashMap<String, bool>, AppError> {
    let image = {
        let images = state.images.lock().await;
        images.get(image_id).cloned()
    };
    let Some(image) = image else {
        return Ok(HashMap::new());
    };
    let targets = index_targets(state, &image, image_id, IndexCoverage::Any).await;
    if targets.is_empty() || parent_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let indexed_empties = tokio::task::spawn_blocking(move || {
        query_snapshot_index_subtree_empties(&targets, &parent_ids)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_subtree_empty_dirs index", err))?;
    Ok(indexed_empties.unwrap_or_else(|err| {
        tracing::warn!("fs_subtree_empty_dirs index err image={image_id}: {err}");
        HashMap::new()
    }))
}
