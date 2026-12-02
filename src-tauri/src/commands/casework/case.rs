//! Case lifecycle IPC.
//!
//! | Command | Purpose |
//! |---|---|
//! | `case_create` | Create the case directory and `case.db` ledger, then acquire the process lock. |
//! | `case_open` | Acquire the process lock, recover the case, and add it to the local registry. |
//! | `case_close` | Write an audit entry, release the ledger connection and process lock, and unload runtime images. |
//! | `case_lock` / `case_unlock` | Set or clear the logical lock. |
//! | `case_remove` | Delete the case's own files and remove its registry entry. |
//! | `case_list` | List registered cases and ledger summaries. |
//! | `case_rename` | Rename the case and update the registry. |
//! | `case_option_query` / `case_option_save` | Read or write per-case key-value settings in `setting`. |
//! | `case_link` | Create a `lovelycarve://` link to the case or an item within it. |
//! | `case_evidence_platform_set` | Override the detected platform. Use `auto` to restore the detected result. |
//!
//! Snapshot orchestration and the `snapshot_*` commands live in
//! `commands::casework::case_snapshot`.

use crate::core::common::ids::ImageId;
use crate::host::AppHandle;
use crate::host::State;

use crate::app::error::AppError;
use crate::core::casework::case::CaseInfo;
use crate::core::casework::case::EvidenceRef;
use crate::state::AppState;

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_create(
    app: AppHandle,
    state: State<'_, AppState>,
    dir: String,
    name: String,
    case_number: Option<String>,
    description: Option<String>,
    examiner: Option<String>,
) -> Result<CaseInfo, AppError> {
    crate::app::workflows::casework::case_create(
        app,
        state,
        dir,
        name,
        case_number,
        description,
        examiner,
    )
    .await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_open(
    app: AppHandle,
    state: State<'_, AppState>,
    dir: String,
) -> Result<CaseInfo, AppError> {
    crate::app::workflows::casework::case_open(app, state, dir).await
}

/// Exit the active case: journal the close, release the ledger connection and
/// the process lock, and unload the case's runtime images.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_close(state: State<'_, AppState>) -> Result<(), AppError> {
    crate::app::workflows::casework::case_close(state).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_active(state: State<'_, AppState>) -> Result<Option<CaseInfo>, AppError> {
    crate::app::workflows::casework::case_active(state).await
}

/// Locally registered cases, most recently opened first, each with its ledger
/// profile.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_list(app: AppHandle) -> Result<Vec<CaseListItem>, AppError> {
    crate::app::workflows::casework::case_list(app).await
}

/// Removes a case: closes it first when it is the active one, deletes only the
/// case's own files (ledger, lock, evidence and staging directories) and drops
/// the registry entry. A directory that no longer exists is only
/// unregistered; a directory without a case ledger is refused — arbitrary
/// directories are never deleted.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_remove(
    app: AppHandle,
    state: State<'_, AppState>,
    dir: String,
) -> Result<(), AppError> {
    crate::app::workflows::casework::case_remove(app, state, dir).await
}

/// Lock the active case (logical lock).
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_lock(state: State<'_, AppState>) -> Result<CaseInfo, AppError> {
    crate::app::workflows::casework::case_lock(state).await
}

/// Unlock the active case.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_unlock(state: State<'_, AppState>) -> Result<CaseInfo, AppError> {
    crate::app::workflows::casework::case_unlock(state).await
}

/// Rename the active case and its registry entry. Locked cases refuse edits.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_rename(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<CaseInfo, AppError> {
    crate::app::workflows::casework::case_rename(app, state, name).await
}

/// Case-level settings; an empty `prefix` returns all of them.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_option_query(
    state: State<'_, AppState>,
    prefix: Option<String>,
) -> Result<Vec<CaseOption>, AppError> {
    crate::app::workflows::casework::case_option_query(state, prefix).await
}

/// Upsert case-level settings.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_option_save(
    state: State<'_, AppState>,
    entries: Vec<CaseOption>,
) -> Result<(), AppError> {
    crate::app::workflows::casework::case_option_save(state, entries).await
}

/// The `lovelycarve://` link of the active case, or of a place in one of its
/// evidence items: a node by ID with an optional byte range, or a path below
/// one of the evidence's root nodes. Opening it in the desktop app shows and
/// highlights the place.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_link(
    state: State<'_, AppState>,
    place: Option<LinkPlace>,
) -> Result<String, AppError> {
    crate::app::workflows::case_link::case_link(state, place).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_evidence_list(state: State<'_, AppState>) -> Result<Vec<EvidenceRef>, AppError> {
    crate::app::workflows::casework::case_evidence_list(state).await
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_evidence_remove(
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<CaseInfo, AppError> {
    crate::app::workflows::casework::case_evidence_remove(state, image_id).await
}

/// Set the examiner's platform for case evidence; `auto` restores detection.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn case_evidence_platform_set(
    state: State<'_, AppState>,
    image_id: ImageId,
    platform: String,
) -> Result<EvidenceRef, AppError> {
    crate::app::workflows::casework::case_evidence_platform_set(state, image_id, platform).await
}

pub use crate::app::workflows::case_link::LinkPlace;
pub use crate::app::workflows::casework::{CaseListItem, CaseOption};
