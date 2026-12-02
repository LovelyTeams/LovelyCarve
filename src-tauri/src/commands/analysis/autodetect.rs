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
//! Both paths register an `autoDetect` task with `TaskManager`. Concurrent runs for the same
//! evidence share a stable ID, registration, and cancellation token, and emit the common
//! `task-lifecycle` event. Before releasing the registration, broadcast the report on
//! [`AUTODETECT_FINISHED_EVENT`], or failure or cancellation on [`AUTODETECT_FAILED_EVENT`]. The
//! task center uses those outcomes. Persist the platform, type, and full JSON report in the
//! evidence ledger when the item belongs to the active case. Without a case, return the report
//! alone. Use `spawn_blocking` for detection because listing partition roots and traversing
//! archives use synchronous I/O.

use crate::core::common::ids::ImageId;
use crate::host::AppHandle;
use crate::host::State;

use crate::app::error::AppError;
use crate::core::analysis::identify::autodetect::AutoDetectReport;
use crate::state::AppState;

/// Trigger detection manually.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn autodetect_evidence(
    app: AppHandle,
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<AutoDetectReport, AppError> {
    crate::app::workflows::identify::autodetect_evidence(app, state, image_id).await
}

pub use crate::app::workflows::identify::{AUTODETECT_FAILED_EVENT, AUTODETECT_FINISHED_EVENT};
