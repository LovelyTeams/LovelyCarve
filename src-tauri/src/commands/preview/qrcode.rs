//! Native-preview QR command. Read the selected node and scan with OpenCV's WeChat detector and
//! image transformations through `core::preview::qrcode`. Report progress on `qr-scan-progress` and
//! accept cooperative cancellation through `task_cancel`. Return the result synchronously to the
//! frontend.

use crate::core::common::ids::{ImageId, NodeId};
use crate::host::{AppHandle, State};
use serde::Serialize;

use crate::core::filesystem::tree::fs_tree;
use crate::core::preview::qrcode::{self, QrScanOutcome};
use crate::state::AppState;
use crate::task_manager::{TaskKind, TaskProgressUnit};
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

/// `qr-scan-progress` payload. The frontend filters by `task_id` to ignore other scans.
#[derive(Debug, Clone, Serialize)]
pub struct QrScanProgress {
    pub task_id: String,
    /// Transform combinations attempted.
    pub attempts: u32,
    /// Total transform combinations.
    pub total: u32,
    /// QR codes found so far.
    pub found: u32,
}

/// Scan the specified node for QR codes. Stop early after finding `expected_count` codes. The
/// frontend supplies `task_id` for progress filtering and cancellation.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn qr_scan(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    expected_count: u32,
    task_id: String,
) -> Result<QrScanOutcome, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;

    let task = state
        .tasks
        .register(task_id.clone(), TaskKind::QrScan, Some(image_id.clone()));
    let resource_permit = state.tasks.acquire_resources(&task).await?;
    let token = task.token();

    let expected = expected_count.max(1);
    let app_for_blk = app.clone();
    let task_for_blk = task_id.clone();
    let tasks_for_blk = state.tasks.clone();

    tokio::task::spawn_blocking(move || -> Result<QrScanOutcome, AppError> {
        let _resource_permit = resource_permit;
        let bytes = fs_tree::read_file(&image, &node_id).map_err(AppError::from)?;
        let mut last_emit = 0u32;
        qrcode::scan(
            &bytes,
            expected,
            |attempts, total, found| {
                // Emit progress at the first and last combinations and every eight in between.
                if attempts == 1 || attempts >= total || attempts.saturating_sub(last_emit) >= 8 {
                    last_emit = attempts;
                    let _ = app_for_blk.emit(
                        "qr-scan-progress",
                        QrScanProgress {
                            task_id: task_for_blk.clone(),
                            attempts,
                            total,
                            found,
                        },
                    );
                    tasks_for_blk.emit_progress(
                        &task_for_blk,
                        TaskProgressUnit::Attempts,
                        attempts as u64,
                        Some(total as u64),
                        Some(format!("found={found}")),
                    );
                }
            },
            || token.is_cancelled(),
        )
        .map_err(|err| {
            if token.is_cancelled() {
                AppError::cancelled("二维码扫描已取消")
            } else {
                AppError::from(err)
            }
        })
    })
    .await
    .map_err(|err| AppError::task_panicked("qr_scan", err))?
}
