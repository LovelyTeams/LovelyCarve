//! IPC for plugin task scheduling.
//!
//! | Command | Purpose |
//! |---|---|
//! | `sched_task_functions` | List schedulable functions. |
//! | `sched_targets_list` | List detected operating systems and targets found by detectors on the evidence. |
//! | `sched_task_create` | Create a task. |
//! | `sched_task_batch_create` | Create tasks for multiple analyzers from one plugin on one target. |
//! | `sched_task_cancel` / `start` / `restart` / `remove` | Control the task lifecycle. |
//! | `sched_evidence_post_actions_set` | Save post-processing actions for the evidence. |
//!
//! The task center lists plugin and built-in tasks through `task_list` and
//! [`crate::app::workflows::task_center`]. Changes use the shared `task-entry` event.
//!
//! Run synchronous scheduler methods that access the ledger through [`on_blocking`] on the blocking
//! thread pool so bursts of plugin writes do not stall the async runtime.

use crate::core::common::ids::{ImageId, NodeId};
use crate::host::State;
use serde::Serialize;

use crate::{
    app::access::loaded_image_app_error,
    commands::app_error::AppError,
    core::{
        analysis::identify::targets::TargetEntry,
        extensions::{
            plugin::evidence_targets,
            task_scheduler::{
                InsertOutcome, SchedBatch, SchedFunction, SchedResult, SchedTaskRecord, TaskParams,
                TaskScheduler,
            },
        },
    },
    state::AppState,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedTaskCreateResponse {
    pub task: SchedTaskRecord,
    /// False means the singleton constraint matched and the command returned the existing task.
    pub created: bool,
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_task_functions(
    state: State<'_, AppState>,
) -> Result<Vec<SchedFunction>, AppError> {
    Ok(state.scheduler.registry().all().to_vec())
}

/// The targets of a loaded image: the operating systems identified on it,
/// each with the volumes it mounts, then what the installed detectors find.
/// Both are cached per image; found targets are looked for again when the
/// installed detectors change.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_targets_list(
    state: State<'_, AppState>,
    image_id: ImageId,
) -> Result<Vec<TargetEntry>, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let targets = std::sync::Arc::clone(&state.targets);
    let definitions = state
        .plugins
        .read()
        .as_ref()
        .map(|manager| manager.definitions())
        .unwrap_or_default();
    tokio::task::spawn_blocking(move || evidence_targets(&targets, &image, &definitions).entries())
        .await
        .map_err(|error| AppError::task_panicked("sched_targets_list", error))
}

/// Creates a task: `systemId` (a target id: an identified system or a found
/// target) for a target-scope analyzer, `nodeId` (and `fileName`) for a
/// file-scope one; `options` by the analyzer's option ids.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)] // Flat IPC fields also generate the CLI options.
pub async fn sched_task_create(
    state: State<'_, AppState>,
    function: String,
    image_id: ImageId,
    node_id: Option<NodeId>,
    file_name: Option<String>,
    system_id: Option<String>,
    options: Option<serde_json::Value>,
) -> Result<SchedTaskCreateResponse, AppError> {
    let params = target_params(node_id, file_name, system_id, options)?;
    let outcome = on_blocking(&state, "sched_task_create", move |scheduler| {
        scheduler.create_task(&function, &image_id, params)
    })
    .await?;
    let created = matches!(outcome, InsertOutcome::Created(_));
    Ok(SchedTaskCreateResponse {
        task: outcome.into_record(),
        created,
    })
}

/// Creates a batch: one task per analyzer of `pluginId` on one target —
/// `systemId`, `nodeId` (and `fileName`), or the whole evidence — either
/// every analyzer that applies to it or the ones `analyzers` names. Each
/// option goes to the analyzers that declare it.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)] // Flat IPC fields also generate the CLI options.
pub async fn sched_task_batch_create(
    state: State<'_, AppState>,
    plugin_id: String,
    analyzers: Option<Vec<String>>,
    image_id: ImageId,
    node_id: Option<NodeId>,
    file_name: Option<String>,
    system_id: Option<String>,
    options: Option<serde_json::Value>,
) -> Result<SchedBatch, AppError> {
    let params = target_params(node_id, file_name, system_id, options)?;
    on_blocking(&state, "sched_task_batch_create", move |scheduler| {
        scheduler.create_batch(
            &plugin_id,
            &analyzers.unwrap_or_default(),
            &image_id,
            params,
        )
    })
    .await
}

/// The task parameters of an IPC target and its options.
fn target_params(
    node_id: Option<NodeId>,
    file_name: Option<String>,
    system_id: Option<String>,
    options: Option<serde_json::Value>,
) -> Result<TaskParams, AppError> {
    let options = match options {
        None | Some(serde_json::Value::Null) => serde_json::Map::new(),
        Some(serde_json::Value::Object(options)) => options,
        Some(_) => return Err(AppError::invalid_input("options 必须是对象")),
    };
    Ok(TaskParams {
        node_id: node_id.map(String::from),
        file_name,
        system_id,
        target_label: None,
        options,
        batch: None,
    })
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_task_cancel(
    state: State<'_, AppState>,
    task_id: i64,
) -> Result<SchedTaskRecord, AppError> {
    Ok(state.scheduler.cancel(task_id).await?)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_task_start(
    state: State<'_, AppState>,
    task_id: i64,
) -> Result<SchedTaskRecord, AppError> {
    Ok(state.scheduler.start(task_id).await?)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_task_restart(
    state: State<'_, AppState>,
    task_id: i64,
) -> Result<SchedTaskRecord, AppError> {
    Ok(state.scheduler.restart(task_id).await?)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_task_remove(
    state: State<'_, AppState>,
    task_id: i64,
) -> Result<SchedTaskRecord, AppError> {
    Ok(state.scheduler.remove(task_id).await?)
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn sched_evidence_post_actions_set(
    state: State<'_, AppState>,
    image_id: ImageId,
    actions_json: Option<String>,
) -> Result<(), AppError> {
    on_blocking(
        &state,
        "sched_evidence_post_actions_set",
        move |scheduler| scheduler.set_evidence_post_actions(&image_id, actions_json.as_deref()),
    )
    .await
}

/// Runs a synchronous scheduler call, which reads or writes the case
/// ledger, on the blocking pool.
async fn on_blocking<T: Send + 'static>(
    state: &State<'_, AppState>,
    command: &'static str,
    call: impl FnOnce(&TaskScheduler) -> SchedResult<T> + Send + 'static,
) -> Result<T, AppError> {
    let scheduler = state.scheduler.clone();
    Ok(tokio::task::spawn_blocking(move || call(&scheduler))
        .await
        .map_err(|error| AppError::task_panicked(command, error))??)
}
