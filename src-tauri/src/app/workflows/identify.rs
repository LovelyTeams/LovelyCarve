//! Platform autodetection IPC, result persistence, and task startup.
//!
//! Detection updates the evidence platform, type, extra metadata, and partition information. It can
//! start in two ways.
//!
//! - [`autodetect_evidence`] runs detection on a manual frontend request (`trigger: manually`) and
//!   returns the full report.
//! - [`spawn_first_task`] starts the background task from `register_and_snapshot` when evidence is
//!   first registered in the case.
//!
//! Both paths register an `autoDetect` task with `TaskManager`. The ID is stable per evidence item,
//! which lets concurrent runs share one registration and cancellation token. The initial task is
//! marked automatic. Report the platform, evidence type, and outcome before releasing the
//! registration so the task center can show them. Broadcast the report on
//! [`AUTODETECT_FINISHED_EVENT`], or a failure or cancellation on [`AUTODETECT_FAILED_EVENT`], for
//! the image information page. If the evidence belongs to the active case, update its ledger row
//! with the platform, type, and full JSON report. Without a case, return the report alone.
//! Detection runs on `spawn_blocking` because partition-root listing and archive traversal use
//! synchronous I/O.

use crate::core::common::ids::ImageId;
use std::sync::Arc;

use crate::host::{AppHandle, State};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::app::access::loaded_image_app_error;
use crate::app::error::{AppError, ErrorCode};
use crate::core::analysis::identify::autodetect::{self, AutoDetectReport};
use crate::core::casework::case::CaseState;
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::state::AppState;
use crate::task_manager::{TaskFlag, TaskKind, TaskLabel, TaskManager, TaskRegistration};

/// Detection completion event carrying an [`AutoDetectReport`].
pub const AUTODETECT_FINISHED_EVENT: &str = "autodetect-finished";
/// Detection failure or cancellation event carrying [`AutoDetectFailed`].
pub const AUTODETECT_FAILED_EVENT: &str = "autodetect-failed";

/// Failure payload. `error` uses the stable IPC command-error shape, with the code `cancelled` for
/// cancellations.
#[derive(Clone, Serialize)]
struct AutoDetectFailed<'a> {
    image_id: &'a str,
    error: &'a AppError,
}

/// Trigger detection manually.
pub async fn autodetect_evidence(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<AutoDetectReport, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let task = register(&state.tasks, &image);
    run_autodetect(&app, &state.tasks, &state.active_case, image, task).await
}

/// Register the initial detection task synchronously so it is visible in the task center before
/// `image_load` returns. Failures are logged and shown in the task center. Evidence loading can
/// still succeed.
pub(crate) fn spawn_first_task(
    app: AppHandle,
    tasks: TaskManager,
    active_case: Arc<Mutex<Option<CaseState>>>,
    image: Arc<EvidenceSession>,
) {
    let task = register(&tasks, &image);
    task.set_automatic();
    tokio::spawn(async move {
        let image_id = image.id.clone();
        if let Err(err) = run_autodetect(&app, &tasks, &active_case, image, task).await {
            if err.code == ErrorCode::Cancelled {
                tracing::debug!("autodetect: first task for {image_id} cancelled");
            } else {
                tracing::warn!("autodetect: first task for {image_id} failed: {err:?}");
            }
        }
    });
}

/// Use a stable task ID per evidence item so a simultaneous initial run and manual rerun share one
/// registration and task center entry.
fn register(tasks: &TaskManager, image: &EvidenceSession) -> TaskRegistration {
    tasks.register(
        format!("autodetect:{}", image.id),
        TaskKind::AutoDetect,
        Some(image.id.clone()),
    )
}

/// Detect and persist results, report the findings and outcome to the registration, then broadcast
/// success or failure. Release the registration last so the domain event precedes the
/// `task-lifecycle` finished event.
async fn run_autodetect(
    app: &AppHandle,
    tasks: &TaskManager,
    active_case: &Mutex<Option<CaseState>>,
    image: Arc<EvidenceSession>,
    task: TaskRegistration,
) -> Result<AutoDetectReport, AppError> {
    let image_id = image.id.clone();
    let outcome = detect_and_persist(tasks, active_case, image, &task).await;
    if let Ok(report) = &outcome {
        task.update(|view| {
            if let Some(platform) = report.platform {
                view.labels
                    .insert(TaskLabel::Platform, platform.as_str().to_owned());
            }
            if !report.display_platform_name.is_empty() {
                view.labels.insert(
                    TaskLabel::PlatformName,
                    report.display_platform_name.clone(),
                );
            }
            view.labels
                .insert(TaskLabel::EvidenceType, report.evidence_type.clone());
            if report.is_backup {
                view.flags.insert(TaskFlag::Backup);
            }
        });
    }
    task.finish_with(&outcome);
    let emitted = match &outcome {
        Ok(report) => app.emit(AUTODETECT_FINISHED_EVENT, report),
        Err(error) => app.emit(
            AUTODETECT_FAILED_EVENT,
            AutoDetectFailed {
                image_id: &image_id,
                error,
            },
        ),
    };
    if let Err(err) = emitted {
        tracing::warn!("autodetect: emit outcome for {image_id}: {err}");
    }
    drop(task);
    outcome
}

async fn detect_and_persist(
    tasks: &TaskManager,
    active_case: &Mutex<Option<CaseState>>,
    image: Arc<EvidenceSession>,
    task: &TaskRegistration,
) -> Result<AutoDetectReport, AppError> {
    // `TaskKind::AutoDetect` is exempt from the background quota, so mark it running immediately.
    let _permit = tasks.acquire_resources(task).await?;
    let cancel = task.token();
    let detection = {
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || autodetect::detect_image(&image, &cancel))
    };
    let report = detection
        .await
        .map_err(|err| AppError::task_panicked("autodetect_evidence", err))?
        .map_err(|cancelled| AppError::cancelled(cancelled.to_string()))?;
    // Skip persistence if cancellation arrives after detection completes.
    if cancel.is_cancelled() {
        return Err(AppError::cancelled(autodetect::DetectCancelled.to_string()));
    }
    persist_report(active_case, &report).await;
    Ok(report)
}

/// Persist the platform, evidence type, and full report, including vendor, display name, backup
/// markers, warnings, and each partition's finding. Silently skip evidence that is absent from the
/// case.
async fn persist_report(active_case: &Mutex<Option<CaseState>>, report: &AutoDetectReport) {
    let detection_json = match serde_json::to_string(report) {
        Ok(json) => json,
        Err(err) => {
            tracing::warn!("autodetect: encode report for {}: {err}", report.image_id);
            return;
        }
    };
    let mut guard = active_case.lock().await;
    let Some(case) = guard.as_mut() else {
        return;
    };
    if !case.has_evidence(&report.image_id) {
        return;
    }
    match case.record_evidence_detection(
        &report.image_id,
        report.platform.map(|platform| platform.as_str()),
        report.evidence_type.as_str(),
        &detection_json,
    ) {
        Ok(true) => tracing::info!(
            "autodetect: evidence {} platform={} type={}",
            report.image_id,
            report.platform.map_or("", |platform| platform.as_str()),
            report.evidence_type
        ),
        Ok(false) => {}
        Err(err) => tracing::warn!("autodetect: update evidence failed: {err}"),
    }
}
