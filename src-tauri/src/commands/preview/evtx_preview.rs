//! Windows event log (EVTX) native-view IPC: the log's digest, filtered pages
//! of its records and single events. The log is indexed once and kept in
//! [`AppState::evtx_session`](crate::state::AppState::evtx_session).

use std::sync::Arc;

use crate::core::common::error::ErrorCode;
use crate::core::common::ids::{ImageId, NodeId, NodeRef};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree;
use crate::core::preview::evtx::{EvtxDigest, EvtxEvent, EvtxLog, EvtxPage, EvtxQuery};
use crate::host::State;
use crate::state::{AppState, EvtxSession};
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

/// Event logs are read whole: Windows caps a log at a configured size
/// (Security defaults to 20 MiB), and records may sit in any chunk.
const EVTX_READ_CAP: usize = 512 * 1024 * 1024;

fn cached_log(
    image: &Arc<EvidenceSession>,
    cache: &mut Option<EvtxSession>,
    image_id: &str,
    node_id: &str,
) -> Result<Arc<EvtxLog>, AppError> {
    let key = NodeRef::new(image_id, node_id);
    if let Some(entry) = cache.as_ref() {
        if entry.key == key {
            return Ok(Arc::clone(&entry.log));
        }
    }
    let mut session = fs_tree::FsSession::new(image);
    let stat = session.file_stat(node_id).map_err(AppError::from)?;
    if stat.size > EVTX_READ_CAP as u64 {
        return Err(AppError::resource_limit(format!(
            "事件日志大于 {} MiB 原类型预览上限；请导出后用专用工具查看。",
            EVTX_READ_CAP / (1024 * 1024)
        )));
    }
    let bytes = session
        .read_file_limited(node_id, EVTX_READ_CAP)
        .map_err(AppError::from)?;
    if bytes.len() as u64 != stat.size {
        return Err(AppError::new(
            ErrorCode::CorruptData,
            format!("事件日志只读到 {} / {} 字节", bytes.len(), stat.size),
        ));
    }
    // Drop the previous log before indexing the next one.
    *cache = None;
    let log = Arc::new(EvtxLog::open(Arc::from(bytes.into_boxed_slice())).map_err(AppError::from)?);
    *cache = Some(EvtxSession {
        key,
        log: Arc::clone(&log),
    });
    Ok(log)
}

async fn with_log<T: Send + 'static>(
    state: &State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    command: &'static str,
    work: impl FnOnce(&EvtxLog) -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    let image = loaded_image_app_error(state, &image_id).await?;
    let cache = state.evtx_session.clone();
    tokio::task::spawn_blocking(move || {
        let log = {
            let mut guard = cache.blocking_lock();
            cached_log(&image, &mut guard, &image_id, &node_id)?
        };
        work(&log)
    })
    .await
    .map_err(|err| AppError::task_panicked(command, err))?
}

/// Indexes a log (or reuses its index) and describes it: header, chunk and
/// record counts, the providers, levels and event IDs it holds, and warnings
/// about damaged chunks and records.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_evtx_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<EvtxDigest, AppError> {
    with_log(&state, image_id, node_id, "fs_evtx_preview", |log| {
        Ok(log.digest().clone())
    })
    .await
}

/// One page of the records `query` matches (all records without one), newest
/// first unless the query says otherwise.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_evtx_records(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    query: Option<EvtxQuery>,
    offset: u64,
    limit: u32,
) -> Result<EvtxPage, AppError> {
    with_log(&state, image_id, node_id, "fs_evtx_records", move |log| {
        log.query(
            &query.unwrap_or_default(),
            usize::try_from(offset).unwrap_or(usize::MAX),
            limit as usize,
        )
        .map_err(AppError::from)
    })
    .await
}

/// One event in full: `System` and data fields, and its XML.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_evtx_event(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    index: u32,
) -> Result<EvtxEvent, AppError> {
    with_log(&state, image_id, node_id, "fs_evtx_event", move |log| {
        log.event(index).map_err(AppError::from)
    })
    .await
}
