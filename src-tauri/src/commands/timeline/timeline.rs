//! IPC for materialized timeline projections.
//!
//! Timeline commands.
//!
//! - `timeline_status` returns `buildRequired`, `running`, `stale`, or `ready` and the database's
//!   startTime/endTime range.
//! - `timeline_start` starts a full rebuild from existing source data. The
//!   `TaskKind::TimelineBuild` task accepts `taskCancel` and reports progress on
//!   `timeline-progress` and `task-progress`.
//! - `timeline_types` groups results by from_app and type for a two-level application and data type
//!   list.
//! - `timeline_count` uses strftime for time-zone-aware time buckets and pages buckets with limit
//!   and offset.
//! - `timeline_datas` pages event details, newest first by default (`tl_time desc`).
//! - `timeline_export` applies the same `TimelineQuery` filters as the event table.
//!
//! Each evidence item has its own timeline (columnar segments named by its `timeline.db`) and
//! every query is scoped by `image_id`. An unbuilt timeline returns empty results without creating
//! anything. Plugin completion updates the timeline through the scheduler, which replaces the
//! run's segment without going through IPC.

use crate::core::common::ids::ImageId;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::host::{AppHandle, State};
use serde::Serialize;

use crate::app::error::AppError;
use crate::commands::quote_csv_field;
use crate::core::casework::case_ledger_volumes::{indexed_volumes, unindexed_volumes};
use crate::core::timeline::timeline_project::{
    self, compute_status, TimelineBuildSummary, TimelineStatusInfo,
};
use crate::core::timeline::timeline_store::{
    self, TimelineBucket, TimelineDataPage, TimelineQuery, TimelineRow, TimelineTypeGroup,
    TimelineView,
};
use crate::state::{AppState, RunRegistration, TimelineBuildRunState};
use crate::task_manager::{TaskCount, TaskKind, TaskOutcome, TaskProgressUnit};

/// Progress event. The frontend filters by `image_id`.
pub const TIMELINE_PROGRESS_EVENT: &str = "timeline-progress";

/// Page limit for event details, shared with global-search hits.
const PAGE_MAX_LIMIT: u64 = 2000;
const PAGE_DEFAULT_LIMIT: u64 = 200;

#[derive(Debug, Clone, Serialize)]
pub struct TimelineProgress {
    pub image_id: String,
    pub done: u64,
    pub total: u64,
    pub rows: u64,
}

#[derive(Debug, Serialize)]
pub struct TimelineExportResult {
    pub output_path: String,
    pub record_count: u64,
}

/// Database-wide time range in the `timeline_range` response. Return `None` for an empty database.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct TimelineRange {
    pub start_time: i64,
    pub end_time: i64,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

async fn active_case_dir(state: &AppState) -> Result<PathBuf, AppError> {
    let active = state.active_case.lock().await;
    active
        .as_ref()
        .map(|case| case.dir.clone())
        .ok_or_else(|| AppError::invalid_input("时间线需要先打开案件"))
}

/// Query projection status, time range, and counts.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_status(
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<TimelineStatusInfo, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let running = state.timeline_builds.lock().contains_key(image_id.as_str());
    let image = state.images.lock().await.get(&image_id).cloned();
    tokio::task::spawn_blocking(move || -> anyhow::Result<TimelineStatusInfo> {
        let mut status = compute_status(&case_dir, &image_id, running)?;
        if let Some(image) = image.filter(|_| status.meta.is_some()) {
            status.unindexed = unindexed_volumes(&image, &indexed_volumes(&case_dir, &image_id)?);
        }
        Ok(status)
    })
    .await
    .map_err(|err| AppError::task_panicked("timeline_status", err))?
    .map_err(|err| AppError::from(err.context("读取时间线状态失败")))
}

/// Start a rebuild and wait for it to finish. Cancel through
/// `taskCancel({taskId: 'timeline-build-<imageId>'})`. Cancellation keeps persisted projections and
/// reports `status=cancelled`.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_start(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<TimelineBuildSummary, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let image = crate::app::access::loaded_image_app_error(&state, &image_id).await?;
    // Serialize rebuilds for an evidence item with a deterministic task ID and `register_if_absent`
    // to reject duplicate starts.
    let task_id = crate::app::workflows::task_center::timeline_task_id(&image_id);
    let Some(task) = state.tasks.register_if_absent(
        task_id.clone(),
        TaskKind::TimelineBuild,
        Some(image_id.clone()),
    ) else {
        return Err(AppError::invalid_input("时间线正在构建，请等待完成后再试"));
    };
    let resource_permit = state.tasks.acquire_resources(&task).await?;
    let token = task.token();
    let started = Instant::now();
    let started_ms = now_ms();
    tracing::info!("timeline_start begin image={image_id}");

    let registration = RunRegistration::insert(
        &state.timeline_builds,
        image_id.to_string(),
        TimelineBuildRunState {
            started_ms,
            done: 0,
            total: 0,
            rows: 0,
        },
    );

    let runs = Arc::clone(&state.timeline_builds);
    let tasks = state.tasks.clone();
    let app_for_progress = app.clone();
    let scan_image_id = image_id.clone();
    let scan_case_dir = case_dir.clone();
    let scan_task_id = task_id.clone();
    let outcome = tokio::task::spawn_blocking(move || -> anyhow::Result<TimelineBuildSummary> {
        let _resource_permit = resource_permit;
        let on_progress = |done: u64, total: u64, rows: u64| {
            let progress = TimelineProgress {
                image_id: scan_image_id.to_string(),
                done,
                total,
                rows,
            };
            if let Err(err) = app_for_progress.emit(TIMELINE_PROGRESS_EVENT, &progress) {
                tracing::warn!("emit {TIMELINE_PROGRESS_EVENT} failed: {err}");
            }
            tasks.update(&scan_task_id, |view| {
                view.counts.insert(TaskCount::Rows, rows);
            });
            tasks.emit_progress(
                &scan_task_id,
                TaskProgressUnit::Entries,
                done,
                (total > 0).then_some(total),
                None,
            );
            if let Some(mut runs) = runs.try_lock() {
                if let Some(run) = runs.get_mut(&progress.image_id) {
                    run.done = done;
                    run.total = total;
                    run.rows = rows;
                }
            }
        };
        timeline_project::run_rebuild_with_image(&scan_case_dir, &image, &token, &on_progress)
    })
    .await;

    drop(registration);
    let built = outcome
        .map_err(|err| AppError::task_panicked("timeline_start", err))
        .and_then(|built| built.map_err(|err| AppError::from(err.context("时间线重建失败"))));
    match &built {
        Ok(summary) => {
            task.update(|view| {
                view.counts.insert(TaskCount::FileRows, summary.file_rows);
                view.counts.insert(TaskCount::EventRows, summary.event_rows);
            });
            task.finish(if summary.status == "cancelled" {
                TaskOutcome::Cancelled
            } else {
                TaskOutcome::Succeeded
            });
        }
        Err(_) => task.finish_with(&built),
    }
    let summary = built?;
    tracing::info!(
        "timeline_start done image={image_id} status={} elapsed={:.3?} files={}/{} events={}/{} skipped={}",
        summary.status,
        started.elapsed(),
        summary.file_rows,
        summary.files_total,
        summary.event_rows,
        summary.events_total,
        summary.skipped_invalid_time
    );
    Ok(summary)
}

/// Two-level application and data type list.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_types(
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<Vec<TimelineTypeGroup>, AppError> {
    let case_dir = active_case_dir(&state).await?;
    tokio::task::spawn_blocking(move || match TimelineView::open(&case_dir, &image_id)? {
        Some(view) => view.types(),
        None => Ok(Vec::new()),
    })
    .await
    .map_err(|err| AppError::task_panicked("timeline_types", err))?
    .map_err(|err| AppError::from(err.context("读取时间线维度失败")))
}

/// Aggregate strftime buckets. `limit=None` returns all buckets.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_count(
    state: State<'_, AppState>,
    image_id: ImageId,
    query: TimelineQuery,
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<Vec<TimelineBucket>, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let offset = offset.unwrap_or(0);
    tokio::task::spawn_blocking(move || match TimelineView::open(&case_dir, &image_id)? {
        Some(view) => view.count_buckets(&query, limit, offset),
        None => Ok(Vec::new()),
    })
    .await
    .map_err(|err| AppError::task_panicked("timeline_count", err))?
    .map_err(|err| AppError::from(err.context("时间线聚合失败")))
}

/// Page event details. Default to `tl_time desc` and accept `asc` or `desc` as the sort order.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_datas(
    state: State<'_, AppState>,
    image_id: ImageId,
    query: TimelineQuery,
    skip: Option<u64>,
    limit: Option<u64>,
    order: Option<String>,
) -> Result<TimelineDataPage, AppError> {
    let case_dir = active_case_dir(&state).await?;
    let ascending = match order.as_deref() {
        None | Some("desc") => false,
        Some("asc") => true,
        Some(other) => return Err(AppError::invalid_input(format!("未知排序方向：{other}"))),
    };
    let page_query = timeline_store::TimelinePageQuery {
        query,
        skip: skip.unwrap_or(0),
        limit: limit.unwrap_or(PAGE_DEFAULT_LIMIT).clamp(1, PAGE_MAX_LIMIT),
        ascending,
    };
    tokio::task::spawn_blocking(move || match TimelineView::open(&case_dir, &image_id)? {
        Some(view) => view.page(&image_id, &page_query),
        None => Ok(TimelineDataPage {
            items: Vec::new(),
            total: 0,
        }),
    })
    .await
    .map_err(|err| AppError::task_panicked("timeline_datas", err))?
    .map_err(|err| AppError::from(err.context("读取时间线明细失败")))
}

/// Time range of an evidence timeline, given by `min/max(tl_time)`.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_range(
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<Option<TimelineRange>, AppError> {
    let case_dir = active_case_dir(&state).await?;
    tokio::task::spawn_blocking(move || -> anyhow::Result<Option<TimelineRange>> {
        let Some(view) = TimelineView::open(&case_dir, &image_id)? else {
            return Ok(None);
        };
        Ok(view
            .time_range()?
            .map(|(start_time, end_time)| TimelineRange {
                start_time,
                end_time,
            }))
    })
    .await
    .map_err(|err| AppError::task_panicked("timeline_range", err))?
    .map_err(|err| AppError::from(err.context("读取时间线范围失败")))
}

/// Stream UTF-8 CSV with a BOM in `tl_time asc` order using the event table's current filters.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn timeline_export(
    state: State<'_, AppState>,
    image_id: ImageId,
    query: TimelineQuery,
    destination: String,
) -> Result<TimelineExportResult, AppError> {
    let case_dir = active_case_dir(&state).await?;
    tokio::task::spawn_blocking(move || -> Result<TimelineExportResult, AppError> {
        let view = TimelineView::open(&case_dir, &image_id)
            .map_err(|err| AppError::from(err.context("导出时间线失败")))?
            .ok_or_else(|| AppError::invalid_input("该检材还没有创建时间线"))?;
        let file = std::fs::File::create_new(&destination)
            .map_err(|err| AppError::from_io("导出时间线", err))?;
        let mut writer = std::io::BufWriter::new(file);
        writer
            .write_all("\u{FEFF}序号,时间,类型,内容,时间类型,来源应用,检材,已删除\r\n".as_bytes())
            .map_err(|err| AppError::from_io("导出时间线", err))?;
        let mut count = 0u64;
        view.export_rows(&image_id, &query, |row: &TimelineRow| {
            let fields = [
                (count + 1).to_string(),
                format_epoch_utc(row.tl_time),
                timeline_store::data_type_name(row.data_type),
                row.content.clone(),
                row.tl_flag.clone(),
                row.from_app.clone(),
                row.eid.clone(),
                if row.deleted { "是" } else { "否" }.to_string(),
            ];
            let line = fields
                .iter()
                .map(|field| quote_csv_field(field))
                .collect::<Vec<_>>()
                .join(",");
            writer
                .write_all(line.as_bytes())
                .and_then(|_| writer.write_all(b"\r\n"))
                .map_err(|err| anyhow::anyhow!("导出时间线失败：{err}"))?;
            count += 1;
            Ok(())
        })
        .map_err(|err| AppError::from(err.context("导出时间线失败")))?;
        writer
            .flush()
            .map_err(|err| AppError::from_io("导出时间线", err))?;
        Ok(TimelineExportResult {
            output_path: destination,
            record_count: count,
        })
    })
    .await
    .map_err(|err| AppError::task_panicked("timeline_export", err))?
}

fn format_epoch_utc(epoch: i64) -> String {
    use chrono::TimeZone;
    chrono::Utc
        .timestamp_opt(epoch, 0)
        .single()
        .map(|datetime| datetime.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| epoch.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_formats_as_utc_display_string() {
        assert_eq!(format_epoch_utc(1704067200), "2024-01-01 00:00:00");
        // Return raw seconds for values outside chrono's range.
        assert_eq!(format_epoch_utc(i64::MAX), i64::MAX.to_string());
    }
}
