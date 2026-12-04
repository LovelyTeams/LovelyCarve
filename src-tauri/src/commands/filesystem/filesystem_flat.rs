//! The flat file listing (`deepsearch` in the frontend,
//! `allowAllFiles` here): `fs_flat_page` and `fs_flat_ext_counts`.
//!
//! A flat request has the shape of a directory request plus one flag: with
//! it set, the start `pid` is not listed one level deep but flattened
//! recursively. `keyword` / `skip` / `limit` / `sort` / `sortdesc` and the
//! expression filters apply as usual, and one response carries the rows and
//! their total (`{data, count}`), both from the same query. Paging only
//! changes `skip`; there are no streamed events.
//!
//! Sources are resolved in the order `fs_children` uses: the case's volume
//! indexes, the session's volume indexes, then a live walk. An index answers
//! a page itself (`core::catalog::volume_index`); the live path first
//! collects the file rows below the start and then cuts the page with the
//! predicates and comparators of `core::catalog::flat_query`, so both paths
//! give the same result for the same query. A walk never descends into a
//! deleted directory, so an index holds none of their subtrees: those are
//! spliced in live here (and kept in `FlatWalkCache`).

use crate::core::common::ids::{ImageId, NodeId};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::host::State;
use serde::Serialize;

use crate::commands::filesystem::filesystem_snapshot_index::{
    case_index_targets, offline_listing_error, session_index_targets, IndexCoverage,
    SnapshotIndexTarget,
};
use crate::core::catalog::flat_query::{
    flat_ext_of, flat_filter_keeps, FlatFileFilter, FlatPageAssembler, FlatSort, FlatSortKey,
    FsFlatPage, FLAT_PAGE_DEFAULT_SIZE, FLAT_PAGE_MAX_SIZE, FLAT_WALK_SAFETY_CAP,
};
use crate::core::catalog::volume_index::{self, FlatIndexPage, FlatPageQuery};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{self, FsNode, FsWalkEntry, NodeKind};
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;
use crate::state::{AppState, FlatWalkCache, FlatWalkKind, FlatWalkRows};
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

/// Count files by extension within the starting scope for the file-category bar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FsFlatExtCounts {
    /// Map lowercase extensions to counts. Use an empty key for files without an extension.
    pub counts: BTreeMap<String, u64>,
    pub total: u64,
}

/// The sources one flat query resolved to. There may be several index
/// targets: one per volume when the start is the image root.
struct FlatSources {
    offline_truncated: bool,
    index_targets: Vec<SnapshotIndexTarget>,
}

/// One normalized flat-view request.
struct FlatRequest {
    image_id: String,
    parent_id: String,
    filter: FlatFileFilter,
    sort: FlatSort,
    skip: usize,
    limit: usize,
}

#[cfg(test)]
#[path = "filesystem_flat_indexed_tests.rs"]
mod indexed_tests;

/// A page of flat file results. `allow_all_files` controls whether to flatten a subtree
/// recursively. Requests without it belong in `fs_children` for directory browsing.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_flat_page(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_id: NodeId,
    allow_all_files: bool,
    keyword: Option<String>,
    sort: Option<String>,
    sortdesc: Option<bool>,
    skip: Option<usize>,
    limit: Option<usize>,
    filter: Option<FlatFileFilter>,
    refresh: Option<bool>,
) -> Result<FsFlatPage, AppError> {
    if !allow_all_files {
        return Err(AppError::invalid_input(
            "全显请求未携带 allowAllFiles 标志；逐级浏览请使用 fs_children",
        ));
    }
    let sort_key =
        match sort.as_deref().filter(|column| !column.is_empty()) {
            None => None,
            Some(column) => Some(FlatSortKey::from_column(column).ok_or_else(|| {
                AppError::invalid_input(format!("全显不支持按列「{column}」排序"))
            })?),
        };
    let mut filter = filter.unwrap_or_default();
    if keyword.is_some() {
        filter.keyword = keyword;
    }
    let request = FlatRequest {
        image_id: image_id.to_string(),
        parent_id: parent_id.to_string(),
        filter: filter.normalized(),
        sort: FlatSort {
            key: sort_key,
            desc: sortdesc.unwrap_or(false),
        },
        skip: skip.unwrap_or(0),
        limit: limit
            .unwrap_or(FLAT_PAGE_DEFAULT_SIZE)
            .clamp(1, FLAT_PAGE_MAX_SIZE),
    };

    let image = loaded_image_app_error(&state, &image_id).await?;
    if refresh.unwrap_or(false) {
        state
            .flat_walk_cache
            .lock()
            .invalidate(&image_id, &parent_id);
    }
    let sources = resolve_sources(&state, &image, &image_id).await;
    let cache = Arc::clone(&state.flat_walk_cache);
    let started = std::time::Instant::now();
    let result =
        tokio::task::spawn_blocking(move || compute_flat_page(&image, sources, &request, &cache))
            .await
            .map_err(|err| AppError::task_panicked("fs_flat_page", err))?;
    match &result {
        Ok(page) => tracing::debug!(
            "fs_flat_page done image={image_id} parent={parent_id} elapsed={:.3?} items={} total={} truncated={}",
            started.elapsed(),
            page.items.len(),
            page.total,
            page.truncated
        ),
        Err(err) => tracing::warn!(
            "fs_flat_page err image={image_id} parent={parent_id} elapsed={:.3?} err={}",
            started.elapsed(),
            err.message
        ),
    }
    result
}

/// Extension histogram for the entire starting subtree. The flat-view category bar counts the full
/// subtree, just as directory browsing counts the entire directory, independently of list filters.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_flat_ext_counts(
    state: State<'_, AppState>,
    image_id: ImageId,
    parent_id: NodeId,
) -> Result<FsFlatExtCounts, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let sources = resolve_sources(&state, &image, &image_id).await;
    let cache = Arc::clone(&state.flat_walk_cache);
    let image_id_for_task = image_id.clone();
    let parent_id_for_task = parent_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        compute_ext_counts(
            &image,
            sources,
            &image_id_for_task,
            &parent_id_for_task,
            &cache,
        )
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_flat_ext_counts", err))?;
    if let Err(err) = &result {
        tracing::warn!(
            "fs_flat_ext_counts err image={image_id} parent={parent_id} err={}",
            err.message
        );
    }
    result
}

/// Resolves the sources in the order `fs_children` uses. Only a complete
/// index (a walk not cut short) may answer a flat listing: a truncated walk
/// recorded directories it never expanded, which cannot be told from empty
/// ones, so whole subtrees would silently go missing — not acceptable in a
/// forensic listing, and the query walks live instead. An offline session
/// shows indexed files only: it takes truncated indexes too, marks the
/// coverage as incomplete and reads nothing live.
async fn resolve_sources(
    state: &State<'_, AppState>,
    image: &EvidenceSession,
    image_id: &str,
) -> FlatSources {
    let case_sources = {
        let active = state.active_case.lock().await;
        active.as_ref().map(|case| {
            let index_targets = case_index_targets(
                case,
                image,
                image_id,
                if image.is_index_only() {
                    IndexCoverage::Any
                } else {
                    IndexCoverage::Complete
                },
            );
            let offline_truncated = image.is_index_only()
                && case.volumes().iter().any(|record| {
                    record.image_id == image_id
                        && (record.truncated
                            || !index_targets
                                .iter()
                                .any(|target| target.volume_key == record.volume_key))
                });
            FlatSources {
                offline_truncated,
                index_targets,
            }
        })
    };
    // With a case open the case alone decides: a start its index covers only
    // in part is walked live, never answered by a session index.
    if let Some(sources) = case_sources {
        return sources;
    }
    FlatSources {
        offline_truncated: false,
        index_targets: session_index_targets(state, image, image_id, IndexCoverage::Complete).await,
    }
}

fn is_flat_row(node: &FsNode) -> bool {
    matches!(node.kind, NodeKind::File | NodeKind::Symlink)
}

fn compute_flat_page(
    image: &Arc<EvidenceSession>,
    sources: FlatSources,
    request: &FlatRequest,
    cache: &parking_lot::Mutex<FlatWalkCache>,
) -> Result<FsFlatPage, AppError> {
    let mut index_pages: Vec<FlatIndexPage> = Vec::new();
    let force_window = sources.index_targets.len() > 1;
    // If the stitched-row count is cached, raise the window start from zero to skip minus that
    // count. An index row in the merged interval `[skip, skip+limit)` cannot appear before its own
    // index.
    let spliced_hint = cache
        .lock()
        .get(
            &request.image_id,
            &request.parent_id,
            FlatWalkKind::DeletedSplice,
        )
        .map(|rows| rows.entries.len())
        .unwrap_or(0);
    for target in &sources.index_targets {
        let indexed = target.open().and_then(|index| {
            volume_index::flat_page(
                &index,
                &FlatPageQuery {
                    volume_key: &target.volume_key,
                    parent_id: &request.parent_id,
                    filter: &request.filter,
                    sort: request.sort,
                    skip: request.skip,
                    limit: request.limit,
                    force_window,
                    window_floor: request.skip.saturating_sub(spliced_hint),
                },
            )
        });
        match indexed {
            Ok(Some(page)) => index_pages.push(page),
            Ok(None) => {}
            Err(err) => tracing::warn!(
                "fs_flat_page index err image={} parent={} volume={}: {err:#}",
                request.image_id,
                request.parent_id,
                target.volume_key
            ),
        }
    }
    if index_pages.len() == 1 && !index_pages[0].windowed {
        // One volume with no deleted directories in scope. SQL already paged through LIMIT/OFFSET
        // and provided the window count.
        let page = index_pages.remove(0);
        tracing::debug!(
            "fs_flat_page index-hit image={} parent={} total={}",
            request.image_id,
            request.parent_id,
            page.total
        );
        return Ok(FsFlatPage {
            items: page.items,
            total: page.total,
            truncated: sources.offline_truncated,
            unreadable: page.unreadable.into_iter().collect(),
        });
    }
    if !index_pages.is_empty() {
        let mut assembler = FlatPageAssembler::new(request.sort, request.skip, request.limit);
        let mut offline_truncated = sources.offline_truncated;
        for page in index_pages {
            if image.is_index_only() && !page.deleted_dirs.is_empty() {
                offline_truncated = true;
            }
            if !image.is_index_only() && !page.deleted_dirs.is_empty() {
                let spliced = deleted_splice_rows(
                    image,
                    &request.image_id,
                    &request.parent_id,
                    page.deleted_dirs,
                    cache,
                )?;
                let (rows, total) = filtered_sorted(&spliced.entries, request);
                assembler.add_sorted_source(rows, total, spliced.truncated);
            }
            assembler.unreadable.extend(page.unreadable);
            assembler.add_sorted_source(page.items, page.total, false);
        }
        tracing::debug!(
            "fs_flat_page index-merge image={} parent={}",
            request.image_id,
            request.parent_id
        );
        let mut page = assembler.finish();
        page.truncated |= offline_truncated;
        return Ok(page);
    }

    if image.is_index_only() {
        let recorded = offline_listing_error(&sources.index_targets, &request.parent_id)?;
        return Err(recorded
            .unwrap_or_else(|| AppError::not_found("此目录未收录在已有索引中，源镜像不可用。")));
    }

    let walked = subtree_walk_rows(image, &request.image_id, &request.parent_id, cache)?;
    tracing::debug!(
        "fs_flat_page live-walk image={} parent={} rows={} truncated={}",
        request.image_id,
        request.parent_id,
        walked.entries.len(),
        walked.truncated
    );
    Ok(page_from_rows(&walked, request))
}

/// Filter and sort the in-memory rows and return all matching rows and their count for the merger.
fn filtered_sorted(rows: &[FsWalkEntry], request: &FlatRequest) -> (Vec<FsWalkEntry>, u64) {
    let mut kept: Vec<&FsWalkEntry> = rows
        .iter()
        .filter(|entry| flat_filter_keeps(entry, &request.filter))
        .collect();
    kept.sort_by(|left, right| request.sort.compare(left, right));
    let total = kept.len() as u64;
    (kept.into_iter().cloned().collect(), total)
}

/// Filter and sort the in-memory rows, skip `skip`, and take `limit`. Report the total after
/// filtering.
fn page_from_rows(walked: &FlatWalkRows, request: &FlatRequest) -> FsFlatPage {
    let mut kept: Vec<&FsWalkEntry> = walked
        .entries
        .iter()
        .filter(|entry| flat_filter_keeps(entry, &request.filter))
        .collect();
    kept.sort_by(|left, right| request.sort.compare(left, right));
    let total = kept.len() as u64;
    let items = kept
        .into_iter()
        .skip(request.skip)
        .take(request.limit)
        .cloned()
        .collect();
    FsFlatPage {
        items,
        total,
        truncated: walked.truncated,
        unreadable: walked.unreadable.clone(),
    }
}

/// The rows spliced in live for the subtrees of deleted directories. The
/// walk behind an index never descends into a deleted directory, while
/// browsing level by level lists their recoverable children live — the flat
/// listing must reach them too. Cached per start; walked again as soon as the
/// reported set of deleted directories changes. A row's path is the deleted
/// directory's path relative to the start, plus the row's path below it.
fn deleted_splice_rows(
    image: &Arc<EvidenceSession>,
    image_id: &str,
    parent_id: &str,
    deleted_dirs: Vec<(String, String)>,
    cache: &parking_lot::Mutex<FlatWalkCache>,
) -> Result<Arc<FlatWalkRows>, AppError> {
    if let Some(cached) = cache
        .lock()
        .get(image_id, parent_id, FlatWalkKind::DeletedSplice)
    {
        if cached.deleted_dirs == deleted_dirs {
            return Ok(cached);
        }
    }
    let mut walker = fs_tree::FsSession::new(image);
    let no_prune = |_node: &FsNode| -> bool { false };
    let mut entries: Vec<FsWalkEntry> = Vec::new();
    let mut truncated = false;
    for (dir_id, dir_path) in &deleted_dirs {
        if truncated {
            break;
        }
        // What is left of a deleted directory often cannot be listed, and
        // nothing claims to cover it.
        let _unlisted_remains = walker
            .walk_visit_from_pruned(
                dir_id,
                &mut |entry| {
                    if is_flat_row(&entry.node) {
                        entries.push(FsWalkEntry {
                            node: entry.node.clone(),
                            path: format!("{dir_path}{}", entry.path),
                        });
                    }
                    if entries.len() >= FLAT_WALK_SAFETY_CAP {
                        truncated = true;
                        return Ok(false);
                    }
                    Ok(true)
                },
                &no_prune,
            )
            .map_err(AppError::from)?;
    }
    let rows = Arc::new(FlatWalkRows {
        entries,
        truncated,
        deleted_dirs,
        unreadable: UnreadableDirectories::default(),
    });
    cache.lock().put(
        image_id,
        parent_id,
        FlatWalkKind::DeletedSplice,
        Arc::clone(&rows),
    );
    Ok(rows)
}

/// The fallback when no index can answer: walk the subtree below the start
/// live and keep its file rows, cached per start for paging, sorting and
/// filtering. The walk is cut at the 5,000,000-row safety cap.
fn subtree_walk_rows(
    image: &Arc<EvidenceSession>,
    image_id: &str,
    parent_id: &str,
    cache: &parking_lot::Mutex<FlatWalkCache>,
) -> Result<Arc<FlatWalkRows>, AppError> {
    if let Some(cached) = cache.lock().get(image_id, parent_id, FlatWalkKind::Subtree) {
        return Ok(cached);
    }
    let mut walker = fs_tree::FsSession::new(image);
    let no_prune = |_node: &FsNode| -> bool { false };
    let mut entries: Vec<FsWalkEntry> = Vec::new();
    let mut truncated = false;
    let unreadable = walker
        .walk_visit_from_pruned(
            parent_id,
            &mut |entry| {
                if is_flat_row(&entry.node) {
                    entries.push(entry.clone());
                }
                if entries.len() >= FLAT_WALK_SAFETY_CAP {
                    truncated = true;
                    return Ok(false);
                }
                Ok(true)
            },
            &no_prune,
        )
        .map_err(AppError::from)?;
    let rows = Arc::new(FlatWalkRows {
        entries,
        truncated,
        deleted_dirs: Vec::new(),
        unreadable,
    });
    cache.lock().put(
        image_id,
        parent_id,
        FlatWalkKind::Subtree,
        Arc::clone(&rows),
    );
    Ok(rows)
}

fn add_rows_to_histogram(rows: &[FsWalkEntry], summary: &mut FsFlatExtCounts) {
    for entry in rows {
        if entry.node.kind != NodeKind::File {
            continue;
        }
        *summary.counts.entry(flat_ext_of(&entry.node)).or_insert(0) += 1;
        summary.total += 1;
    }
}

fn compute_ext_counts(
    image: &Arc<EvidenceSession>,
    sources: FlatSources,
    image_id: &str,
    parent_id: &str,
    cache: &parking_lot::Mutex<FlatWalkCache>,
) -> Result<FsFlatExtCounts, AppError> {
    let mut summary = FsFlatExtCounts::default();
    let mut index_hit = false;
    for target in &sources.index_targets {
        let indexed = target
            .open()
            .and_then(|index| volume_index::flat_ext_counts(&index, &target.volume_key, parent_id));
        match indexed {
            Ok(Some(counts)) => {
                index_hit = true;
                for (extension, count) in counts.counts {
                    *summary.counts.entry(extension).or_insert(0) += count;
                }
                summary.total += counts.total;
                if !image.is_index_only() && !counts.deleted_dirs.is_empty() {
                    let spliced =
                        deleted_splice_rows(image, image_id, parent_id, counts.deleted_dirs, cache)?;
                    add_rows_to_histogram(&spliced.entries, &mut summary);
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(
                "fs_flat_ext_counts index err image={image_id} parent={parent_id} volume={}: {err:#}",
                target.volume_key
            ),
        }
    }
    if index_hit {
        return Ok(summary);
    }

    let walked = subtree_walk_rows(image, image_id, parent_id, cache)?;
    add_rows_to_histogram(&walked.entries, &mut summary);
    Ok(summary)
}
