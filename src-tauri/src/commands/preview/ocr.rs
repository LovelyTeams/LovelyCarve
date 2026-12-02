//! Native-preview OCR command. Read the selected image and return PP-OCRv6 output synchronously,
//! using `core::preview::ocr`. `predict` is a single non-interruptible call and emits no progress.
//! Register with `TaskManager` to reserve the correct CPU or GPU slot. Load the inference component
//! before registering so it can report the execution provider. Return an error if it is missing or
//! lacks OCR.

use crate::core::common::ids::{ImageId, NodeId};
use crate::host::State;

use crate::core::filesystem::tree::fs_tree;
use crate::core::preview::ocr::{self, OcrOutcome};
use crate::state::AppState;
use crate::task_manager::{TaskKind, TaskProgressUnit};
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

/// Recognize text in the specified image node.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn ocr_scan(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    task_id: Option<String>,
) -> Result<OcrOutcome, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(ocr::ensure_available)
        .await
        .map_err(|err| AppError::task_panicked("ocr_scan", err))?
        .map_err(AppError::from)?;
    let task_id = task_id.unwrap_or_else(|| format!("ocr:{}", uuid::Uuid::new_v4()));
    let task_id_for_progress = task_id.clone();
    let task = state
        .tasks
        .register(task_id, TaskKind::OcrScan, Some(image_id));
    let resource_permit = state.tasks.acquire_resources(&task).await?;
    state.tasks.emit_progress(
        &task_id_for_progress,
        TaskProgressUnit::Attempts,
        0,
        Some(1),
        Some("ocr:recognizing".to_string()),
    );
    let tasks = state.tasks.clone();

    tokio::task::spawn_blocking(move || -> Result<OcrOutcome, AppError> {
        let _resource_permit = resource_permit;
        let bytes = fs_tree::read_file(&image, &node_id).map_err(AppError::from)?;
        let outcome = ocr::recognize(&bytes).map_err(AppError::from);
        if outcome.is_ok() {
            tasks.emit_progress(
                &task_id_for_progress,
                TaskProgressUnit::Attempts,
                1,
                Some(1),
                Some("ocr:done".to_string()),
            );
        }
        outcome
    })
    .await
    .map_err(|err| AppError::task_panicked("ocr_scan", err))?
}
