//! Recover Windows drive letters from `MountedDevices` in the SYSTEM registry hive. Match
//! partitions by MBR disk signature and offset or by unique GPT partition GUID, then map partition
//! IDs to drive letters. Use `spawn_blocking` for NTFS reads and multi-MiB hive parsing so Tokio
//! can continue running. The frontend requests the mapping asynchronously after rendering directory
//! roots and adds the drive letters to partition nodes.
//!
//! With an active case, cache results in SQLite through `core::casework::drive_letter_store`.
//! Evidence is immutable, so a cache hit avoids reading the hive again. Keep the legacy JSON
//! sidecar as a compatibility fallback. Cache only nonempty reports so detection can retry later,
//! for example after BitLocker is unlocked. Other empty results include non-Windows evidence and
//! hives without MountedDevices. Without a case, parse on demand for the session.

use crate::core::common::ids::ImageId;
use crate::host::State;

use crate::core::analysis::identify::win_drive_letters::{
    read_image_drive_letters, DriveLetterReport,
};
use crate::core::casework::drive_letter_store;
use crate::state::AppState;
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn win_drive_letters(
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<DriveLetterReport, AppError> {
    // Return a cached case result without reading the image or parsing the hive. Hold the case lock
    // only long enough to get its directory. Keeping it through `spawn_blocking` would block the
    // entire case during parsing.
    let case_dir = {
        let guard = state.active_case.lock().await;
        guard.as_ref().map(|case| case.dir.clone())
    };
    if let Some(dir) = &case_dir {
        match drive_letter_store::load(dir, &image_id) {
            Ok(Some(report)) => return Ok(report),
            Ok(None) => {}
            Err(err) => {
                // Log corrupt caches and unsupported newer versions, then parse on demand so
                // browsing can continue.
                tracing::warn!("drive-letter store: load image={image_id} failed: {err}");
            }
        }
    }

    // Parse on demand on a cache miss.
    let image = loaded_image_app_error(&state, &image_id).await?;
    let report = tokio::task::spawn_blocking(move || read_image_drive_letters(&image))
        .await
        .map_err(|err| AppError::task_panicked("win_drive_letters", err))?;

    // Persist only a nonempty report and only if a case is open. Reacquire the lock because a case
    // may have opened during parsing.
    if !report.assignments.is_empty() {
        let dir = {
            let guard = state.active_case.lock().await;
            guard.as_ref().map(|case| case.dir.clone())
        };
        if let Some(dir) = dir {
            if let Err(err) = drive_letter_store::save(&dir, &image_id, &report) {
                tracing::warn!("drive-letter store: persist image={image_id} failed: {err}");
            } else {
                tracing::info!(
                    "drive-letter store: persisted image={image_id} count={}",
                    report.assignments.len()
                );
            }
        }
    }

    Ok(report)
}
