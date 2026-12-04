//! IPC for background global search and persisted hits.
//!
//! `global_search_start` registers a cancellable `TaskKind::GlobalSearch` task and immediately
//! writes a `running` row, which also serves as search history. Stream hits to
//! [`crate::core::search::global_search_store`]. The frontend pages through
//! `global_search_hits_page` and polls for new hits using `after_seq`. Report progress through both
//! `global-search-progress` and `task-progress`. On cancellation, retain persisted hits and mark
//! the row `cancelled`. Export uses the same filters and deduplication as the table.
//! `global_search_hash` runs the MD5 pass of hash deduplication on a finished search as its own
//! `TaskKind::SearchHash` task.

use crate::core::common::ids::ImageId;
use crate::core::filesystem::evidence_session::EvidenceSession;
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::host::{AppHandle, State};
use serde::Serialize;

use crate::app::error::AppError;
use crate::core::search::global_search::{
    self, GlobalSearchOptions, GlobalSearchParams, GlobalSearchSummary, HitHashParams,
    HitHashSummary,
};
use crate::core::search::global_search_store::{
    self, GlobalSearchDistinct, GlobalSearchMeta, GlobalSearchPage, GlobalSearchPageQuery,
};
use crate::core::search::keyword::keyword_search::MatcherSet;
use crate::state::{AppState, GlobalSearchRunState, RunRegistration};
use crate::task_manager::{TaskCount, TaskFlag, TaskKind, TaskOutcome, TaskProgressUnit};
use {crate::app::access::loaded_image_app_error, crate::commands::quote_csv_field};

/// Progress event. The frontend filters by `search_id` and `image_id`.
pub const GLOBAL_SEARCH_PROGRESS_EVENT: &str = "global-search-progress";

/// Maximum hit page size for scroll prefetch.
const PAGE_MAX_LIMIT: u64 = 2000;
const PAGE_DEFAULT_LIMIT: u64 = 200;
/// Maximum time to wait for scanning to stop when deleting an active search.
const DELETE_CANCEL_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
pub struct GlobalSearchProgress {
    pub search_id: String,
    pub image_id: String,
    pub files_done: u64,
    pub files_total: u64,
    pub hits: u64,
    pub matched_files: u64,
}

#[derive(Debug, Serialize)]
pub struct GlobalSearchExportResult {
    pub output_path: String,
    pub record_count: u64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Deduplicate keywords and regexes in first-seen order. Drop entries that are blank after
/// trimming.
fn normalize_patterns(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Start global search and return its summary after scanning, including partial results with
/// `status=cancelled` where applicable. Call `taskCancel({taskId: searchId})` to cancel.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn global_search_start(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: ImageId,
    search_id: String,
    options: GlobalSearchOptions,
) -> Result<GlobalSearchSummary, AppError> {
    let keywords = normalize_patterns(&options.keys);
    let regexes = normalize_patterns(&options.regexes);
    if keywords.is_empty() && regexes.is_empty() {
        return Err(AppError::invalid_input("至少需要一个关键词或正则"));
    }
    let encodings = global_search::resolve_encodings(&options.codepages)
        .map_err(|err| AppError::invalid_input(err.to_string()))?;
    let mut patterns = keywords.clone();
    patterns.extend(regexes.iter().cloned());
    let keyword_count = keywords.len();
    let matchers = MatcherSet::build_plan(&keywords, &regexes, options.match_case, &encodings)
        .map_err(AppError::invalid_input)?;

    // Register the cancellation token before the first await so an early cancellation cannot miss
    // it.
    let task = state.tasks.register(
        search_id.clone(),
        TaskKind::GlobalSearch,
        Some(image_id.clone()),
    );
    task.update(|view| view.subject = patterns.clone());
    let resource_permit = state.tasks.acquire_resources(&task).await?;
    let token = task.token();
    let started = Instant::now();
    tracing::info!(
        "global_search_start begin image={image_id} search={search_id} keys={} regexes={} codepages={} scope_parts={} tags={} nodes={}",
        keywords.len(),
        regexes.len(),
        encodings.len(),
        options.scope.partitions.len(),
        options.scope.tags.len(),
        options.scope.tree_nodes.len()
    );

    let image = loaded_image_app_error(&state, &image_id).await?;
    let case_dir = {
        let active = state.active_case.lock().await;
        let case = active
            .as_ref()
            .ok_or_else(|| AppError::invalid_input("全局搜索需要先打开案件"))?;
        if !case.has_evidence(&image_id) {
            return Err(AppError::invalid_input("检材不在当前案件中"));
        }
        case.dir.clone()
    };

    // Persist the task row before scanning so it is visible as history immediately.
    let started_ms = now_ms();
    let meta = GlobalSearchMeta {
        search_id: search_id.clone(),
        image_id: image_id.to_string(),
        keywords,
        regexes,
        codepages: options.codepages.clone(),
        match_case: options.match_case,
        search_deleted: options.search_deleted,
        search_empty_space: options.search_empty_space,
        calc_hash: options.calc_hash,
        scope_json: serde_json::to_string(&serialize_scope(&options))
            .map_err(|err| AppError::internal(format!("序列化搜索范围失败：{err}")))?,
        status: "running".to_string(),
        error: None,
        started_ms,
        finished_ms: None,
        files_total: 0,
        files_scanned: 0,
        matched_file_count: 0,
        total_matches: 0,
        record_count: 0,
        read_errors: 0,
        truncated: false,
        unindexed: Vec::new(),
    };
    // Register the search as live before writing the running row. The task list reads rows before
    // the live set, so a newly started search cannot be mistaken for an orphan.
    let registration = RunRegistration::insert(
        &state.global_searches,
        search_id.clone(),
        GlobalSearchRunState {
            image_id: image_id.to_string(),
            started_ms,
            files_done: 0,
            files_total: 0,
            hits: 0,
            matched_files: 0,
        },
    );
    let init_meta = meta.clone();
    let init_case_dir = case_dir.clone();
    let created = match tokio::task::spawn_blocking(move || {
        global_search_store::create_running(&init_case_dir, &init_meta)
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(AppError::from(err.context("创建搜索任务记录失败"))),
        Err(err) => Err(AppError::task_panicked("global_search_start", err)),
    };
    if let Err(error) = created {
        drop(registration);
        return Err(error);
    }

    let log_image_id = image_id.clone();
    let log_search_id = search_id.clone();
    let runs = Arc::clone(&state.global_searches);
    let tasks = state.tasks.clone();
    let app_for_progress = app.clone();
    // Move clones needed for scanning into the closure. Keep the originals to write the final
    // status and remove the registration.
    let scan_image = Arc::clone(&image);
    let scan_case_dir = case_dir.clone();
    let scan_image_id = image_id.clone();
    let scan_search_id = search_id.clone();
    let outcome = tokio::task::spawn_blocking(move || -> anyhow::Result<GlobalSearchSummary> {
        let _resource_permit = resource_permit;
        let on_progress = |files_done: u64, files_total: u64, hits: u64, matched_files: u64| {
            let progress = GlobalSearchProgress {
                search_id: scan_search_id.clone(),
                image_id: scan_image_id.to_string(),
                files_done,
                files_total,
                hits,
                matched_files,
            };
            if let Err(err) = app_for_progress.emit(GLOBAL_SEARCH_PROGRESS_EVENT, &progress) {
                tracing::warn!("emit {GLOBAL_SEARCH_PROGRESS_EVENT} failed: {err}");
            }
            tasks.update(&progress.search_id, |view| {
                view.counts.insert(TaskCount::Hits, hits);
                view.counts.insert(TaskCount::MatchedFiles, matched_files);
            });
            tasks.emit_progress(
                &progress.search_id,
                TaskProgressUnit::Entries,
                files_done,
                Some(files_total),
                None,
            );
            if let Some(mut runs) = runs.try_lock() {
                if let Some(run) = runs.get_mut(&progress.search_id) {
                    run.files_done = files_done;
                    run.files_total = files_total;
                    run.hits = hits;
                    run.matched_files = matched_files;
                }
            }
        };
        let params = GlobalSearchParams {
            image: &scan_image,
            case_dir: &scan_case_dir,
            image_id: &scan_image_id,
            search_id: &scan_search_id,
            options: &options,
            patterns: &patterns,
            keyword_count,
            matchers: &matchers,
            cancel_flag: &token,
            on_progress: &on_progress,
            tuning: global_search::ScanTuning::default(),
        };
        global_search::run_global_search(&params)
    })
    .await;
    let scanned = match outcome {
        Ok(Ok(summary)) => Ok(summary),
        Ok(Err(err)) => Err(AppError::from(err.context("全局搜索执行失败"))),
        Err(err) => Err(AppError::task_panicked("global_search_start", err)),
    };

    // Write a final status, including failed when scanning errors, and trim old tasks. Remove the
    // live registration only after persisting the final status so the task list can recover orphan
    // rows.
    let mut final_meta = meta;
    final_meta.finished_ms = Some(now_ms());
    match &scanned {
        Ok(summary) => {
            final_meta.status = summary.status.clone();
            final_meta.files_total = summary.files_total;
            final_meta.files_scanned = summary.files_scanned;
            final_meta.matched_file_count = summary.matched_file_count;
            final_meta.total_matches = summary.total_matches;
            final_meta.read_errors = summary.read_errors;
            final_meta.truncated = summary.truncated;
            final_meta.unindexed = summary.unindexed.clone();
        }
        Err(error) => {
            final_meta.status = "failed".to_string();
            final_meta.error = Some(error.message.clone());
        }
    }
    let finish_case_dir = case_dir.clone();
    let finish_meta = final_meta.clone();
    let finish_result = tokio::task::spawn_blocking(move || {
        global_search_store::finish(&finish_case_dir, &finish_meta)
    })
    .await;
    // Log a warning if writing the final status fails and still return the search result. The task
    // list will mark the orphaned running row failed after the registration is removed.
    match finish_result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(
                "global_search finish meta failed image={log_image_id} search={log_search_id}: {err:#}"
            );
        }
        Err(err) => {
            tracing::warn!(
                "global_search finish meta task crashed image={log_image_id} search={log_search_id}: {err}"
            );
        }
    }
    drop(registration);
    match &scanned {
        Ok(summary) => {
            task.update(|view| {
                view.counts.insert(TaskCount::Hits, summary.total_matches);
                view.counts
                    .insert(TaskCount::MatchedFiles, summary.matched_file_count);
                if summary.truncated {
                    view.flags.insert(TaskFlag::Truncated);
                }
            });
            task.finish(if summary.status == "cancelled" {
                TaskOutcome::Cancelled
            } else {
                TaskOutcome::Succeeded
            });
        }
        Err(_) => task.finish_with(&scanned),
    }
    let summary = scanned?;

    tracing::info!(
        "global_search_start done image={log_image_id} search={log_search_id} status={} elapsed={:.3?} files={}/{} matched={} matches={} truncated={}",
        summary.status,
        started.elapsed(),
        summary.files_scanned,
        summary.files_total,
        summary.matched_file_count,
        summary.total_matches,
        summary.truncated
    );
    Ok(summary)
}

/// Serialize the scope for display: partition, tag, or tree node.
fn serialize_scope(options: &GlobalSearchOptions) -> serde_json::Value {
    serde_json::json!({
        "partitions": options.scope.partitions,
        "tags": options.scope.tags,
        "treeNodes": options.scope.tree_nodes,
    })
}

/// Page hits with server-side filters, deduplication, and incremental updates. `distinct` can be
/// `file` or `sha256`, and `after_seq` is the polling cursor.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn global_search_hits_page(
    state: State<'_, AppState>,
    image_id: ImageId,
    search_id: String,
    skip: Option<u64>,
    limit: Option<u64>,
    keyword: Option<String>,
    distinct: Option<String>,
    after_seq: Option<u64>,
) -> Result<GlobalSearchPage, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let query = GlobalSearchPageQuery {
        search_id,
        skip: skip.unwrap_or(0),
        limit: limit.unwrap_or(PAGE_DEFAULT_LIMIT).clamp(1, PAGE_MAX_LIMIT),
        keyword,
        distinct: GlobalSearchDistinct::parse(distinct.as_deref())
            .map_err(|err| AppError::invalid_input(err.to_string()))?,
        after_seq,
    };
    tokio::task::spawn_blocking(move || global_search_store::page(&case_dir, &image_id, &query))
        .await
        .map_err(|err| AppError::task_panicked("global_search_hits_page", err))?
        .map_err(|err| AppError::from(err.context("读取搜索命中失败")))
}

/// Task id of a search's MD5 pass; one pass per search runs at a time.
pub fn hash_task_id(search_id: &str) -> String {
    format!("search-hash:{search_id}")
}

/// Compute the MD5 of every file a finished search hit that has none yet, so its hits can be
/// deduplicated by hash (`distinct=md5`). An MD5 the file list already holds is reused; new ones
/// are stored on the hits and in the evidence's digest store, where the file list shows them. A
/// read that met unreadable sectors filled with zeroes stores no digest. Runs as task
/// `search-hash:<search id>` (cancel it with `task_cancel`) and reports files done and in all on
/// `task-progress`. Refused while the search runs or the same pass already runs. A cancelled pass
/// keeps what it stored and returns `status=cancelled`.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn global_search_hash(
    state: State<'_, AppState>,
    image_id: ImageId,
    search_id: String,
) -> Result<HitHashSummary, AppError> {
    if state.global_searches.lock().contains_key(&search_id) {
        return Err(AppError::invalid_input("搜索尚未结束"));
    }
    let task_id = hash_task_id(&search_id);
    let Some(task) = state.tasks.register_if_absent(
        task_id.clone(),
        TaskKind::SearchHash,
        Some(image_id.clone()),
    ) else {
        return Err(AppError::invalid_input("正在计算这次搜索的命中文件哈希"));
    };
    let (image, case_dir, meta) = match prepare_hash(&state, &image_id, &search_id).await {
        Ok(prepared) => prepared,
        Err(error) => {
            task.finish(TaskOutcome::of(&Err::<(), _>(error.clone())));
            return Err(error);
        }
    };
    task.update(|view| {
        view.subject = meta.keywords.iter().chain(&meta.regexes).cloned().collect();
    });
    let resource_permit = state.tasks.acquire_resources(&task).await?;
    let tasks = state.tasks.clone();
    let started = Instant::now();
    let outcome = tokio::task::spawn_blocking(move || -> Result<HitHashSummary, AppError> {
        let _resource_permit = resource_permit;
        let token = task.token();
        let on_progress = |done: u64, total: u64| {
            tasks.emit_progress(&task_id, TaskProgressUnit::Entries, done, Some(total), None);
        };
        let result = global_search::hash_hit_files(&HitHashParams {
            image: &image,
            case_dir: &case_dir,
            image_id: &image_id,
            search_id: &search_id,
            cancel: &token,
            on_progress: &on_progress,
        })
        .map_err(|err| AppError::from(err.context("计算命中文件哈希失败")));
        match &result {
            Ok(summary) if summary.status == "cancelled" => task.finish(TaskOutcome::Cancelled),
            Ok(_) => task.finish(TaskOutcome::Succeeded),
            Err(_) => task.finish_with(&result),
        }
        result
    })
    .await
    .map_err(|err| AppError::task_panicked("global_search_hash", err))?;
    if let Ok(summary) = &outcome {
        tracing::info!(
            "global_search_hash done search={} status={} elapsed={:.3?} files={} reused={} hashed={} failed={} read_faults={}",
            summary.search_id,
            summary.status,
            started.elapsed(),
            summary.files,
            summary.reused,
            summary.hashed,
            summary.failed,
            summary.read_faults
        );
    }
    outcome
}

/// The evidence, case directory and stored search the MD5 pass works on.
async fn prepare_hash(
    state: &State<'_, AppState>,
    image_id: &ImageId,
    search_id: &str,
) -> Result<(Arc<EvidenceSession>, PathBuf, GlobalSearchMeta), AppError> {
    let image = loaded_image_app_error(state, image_id).await?;
    let case_dir = {
        let active = state.active_case.lock().await;
        let case = active
            .as_ref()
            .ok_or_else(|| AppError::invalid_input("全局搜索需要先打开案件"))?;
        if !case.has_evidence(image_id) {
            return Err(AppError::invalid_input("检材不在当前案件中"));
        }
        case.dir.clone()
    };
    let lookup_dir = case_dir.clone();
    let lookup_image = image_id.clone();
    let lookup_search = search_id.to_string();
    let meta = tokio::task::spawn_blocking(move || {
        global_search_store::history_get(&lookup_dir, &lookup_image, &lookup_search)
    })
    .await
    .map_err(|err| AppError::task_panicked("global_search_hash", err))?
    .map_err(|err| AppError::from(err.context("读取搜索任务失败")))?
    .ok_or_else(|| AppError::not_found(format!("找不到搜索：{search_id}")))?;
    Ok((image, case_dir, meta))
}

/// List tasks including active searches. Repair orphaned running rows as failed. The panel polls
/// every two seconds while a search is active. Reads do not create the database or tables. Orphan
/// repair waits only briefly for the write lock. See
/// [`global_search_store::history_list`]）。
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn global_search_history_list(
    state: State<'_, AppState>,
    image_id: ImageId,
    limit: Option<u32>,
) -> Result<Vec<GlobalSearchMeta>, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let limit = limit.unwrap_or(50).clamp(1, 100);
    let runs = Arc::clone(&state.global_searches);
    tokio::task::spawn_blocking(move || {
        global_search_store::history_list(&case_dir, &image_id, limit, || {
            runs.lock().keys().cloned().collect()
        })
    })
    .await
    .map_err(|err| AppError::task_panicked("global_search_history_list", err))?
    .map_err(|err| AppError::from(err.context("读取搜索任务列表失败")))
}

/// Delete a search and all its hits. Cancel an active scan and wait for it to stop before deleting.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn global_search_history_delete(
    state: State<'_, AppState>,
    image_id: ImageId,
    search_id: String,
) -> Result<bool, AppError> {
    let running = {
        let runs = state.global_searches.lock();
        runs.get(&search_id)
            .is_some_and(|run| run.image_id == image_id)
    };
    if running {
        state.tasks.cancel(&search_id);
        let deadline = Instant::now() + DELETE_CANCEL_WAIT;
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let still_running = state.global_searches.lock().contains_key(&search_id);
            if !still_running {
                break;
            }
        }
    }
    let case_dir = active_case_dir(&state).await?;
    let delete_case_dir = case_dir.clone();
    let delete_image_id = image_id.clone();
    let delete_search_id = search_id.clone();
    let deleted = tokio::task::spawn_blocking(move || {
        global_search_store::delete(&delete_case_dir, &delete_image_id, &delete_search_id)
    })
    .await
    .map_err(|err| AppError::task_panicked("global_search_history_delete", err))?
    .map_err(|err| AppError::from(err.context("删除搜索任务失败")))?;
    state.global_searches.lock().remove(&search_id);
    Ok(deleted)
}

/// Stream hits as UTF-8 CSV with a BOM using the table's current filters and deduplication. Write
/// one row at a time to bound memory.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn global_search_export(
    state: State<'_, AppState>,
    image_id: ImageId,
    search_id: String,
    destination: String,
    keyword: Option<String>,
    distinct: Option<String>,
) -> Result<GlobalSearchExportResult, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let query = GlobalSearchPageQuery {
        search_id,
        skip: 0,
        limit: u64::MAX,
        keyword,
        distinct: GlobalSearchDistinct::parse(distinct.as_deref())
            .map_err(|err| AppError::invalid_input(err.to_string()))?,
        after_seq: None,
    };
    tokio::task::spawn_blocking(move || -> Result<GlobalSearchExportResult, AppError> {
        let file = std::fs::File::create_new(&destination)
            .map_err(|err| AppError::from_io("导出全局搜索结果", err))?;
        let mut writer = std::io::BufWriter::new(file);
        writer
            .write_all("\u{FEFF}序号,偏移,长度,编码,类型,模式,文件名,路径,大小,命中数,MD5,SHA256,来源,上下文\r\n".as_bytes())
            .map_err(|err| AppError::from_io("导出全局搜索结果", err))?;
        let mut count = 0u64;
        global_search_store::export_rows(&case_dir, &image_id, &query, |hit| {
            let fields = [
                hit.hit_seq.to_string(),
                format!("{:X}h", hit.file_offset),
                format!("0x{:X}", hit.match_len),
                hit.encoding.clone(),
                if hit.pattern_kind == "regex" { "正则".to_string() } else { "关键词".to_string() },
                hit.pattern.clone(),
                hit.file_name.clone(),
                hit.file_path.clone(),
                hit.file_size.to_string(),
                hit.match_count.to_string(),
                hit.md5.clone(),
                hit.sha256.clone(),
                source_kind_label(&hit.source_kind).to_string(),
                hit.context_preview.clone(),
            ];
            let row = fields
                .iter()
                .map(|field| quote_csv_field(field))
                .collect::<Vec<_>>()
                .join(",");
            writer
                .write_all(row.as_bytes())
                .and_then(|_| writer.write_all(b"\r\n"))
                .map_err(|err| anyhow::anyhow!("导出全局搜索结果失败：{err}"))?;
            count += 1;
            Ok(())
        })
        .map_err(|err| AppError::from(err.context("导出全局搜索结果失败")))?;
        writer
            .flush()
            .map_err(|err| AppError::from_io("导出全局搜索结果", err))?;
        Ok(GlobalSearchExportResult {
            output_path: destination,
            record_count: count,
        })
    })
    .await
    .map_err(|err| AppError::task_panicked("global_search_export", err))?
}

fn source_kind_label(source_kind: &str) -> &'static str {
    match source_kind {
        "unallocated" => "未分配",
        "diskgap" => "分区间隙",
        _ => "文件",
    }
}

async fn active_case_dir(state: &AppState) -> Result<PathBuf, AppError> {
    let active = state.active_case.lock().await;
    active
        .as_ref()
        .map(|case| case.dir.clone())
        .ok_or_else(|| AppError::invalid_input("全局搜索需要先打开案件"))
}
