//! Registry hive native-view IPC: the hive's digest, one key's subkeys and
//! values, one value in full, and a search of the whole hive. The hive is
//! opened once, with the `.LOG1` / `.LOG2` beside it replayed when it is
//! dirty, and kept in [`AppState::registry_session`](crate::state::AppState::registry_session).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::core::common::error::ErrorCode;
use crate::core::common::ids::{ImageId, NodeId, NodeRef};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree::{self, NodeKind};
use crate::core::preview::registry::{
    RegistryDigest, RegistryHive, RegistryKeyAddress, RegistryKeyView, RegistryLog, RegistrySearch,
    RegistrySearchResult, RegistryValueDetail,
};
use crate::host::State;
use crate::state::{AppState, RegistrySession};
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

/// Hives are read whole; notatin follows cell offsets across the file.
const HIVE_READ_CAP: usize = 512 * 1024 * 1024;
/// Keys one search step reads before it lets other requests at the hive.
const SEARCH_STEP_KEYS: usize = 2000;

fn read_whole(
    session: &mut fs_tree::FsSession,
    node_id: &str,
    what: &str,
) -> Result<Vec<u8>, AppError> {
    let stat = session.file_stat(node_id).map_err(AppError::from)?;
    if stat.size > HIVE_READ_CAP as u64 {
        return Err(AppError::resource_limit(format!(
            "{what}大于 {} MiB 原类型预览上限；请导出后用专用工具查看。",
            HIVE_READ_CAP / (1024 * 1024)
        )));
    }
    let bytes = session
        .read_file_limited(node_id, HIVE_READ_CAP)
        .map_err(AppError::from)?;
    if bytes.len() as u64 != stat.size {
        return Err(AppError::new(
            ErrorCode::CorruptData,
            format!("{what}只读到 {} / {} 字节", bytes.len(), stat.size),
        ));
    }
    Ok(bytes)
}

/// The hive's `.LOG1` and `.LOG2` in its directory, in that order.
fn transaction_logs(
    image: &Arc<EvidenceSession>,
    session: &mut fs_tree::FsSession,
    node_id: &str,
    parent_id: Option<&str>,
) -> Vec<RegistryLog> {
    let Some(parent) = parent_id else {
        return Vec::new();
    };
    let siblings = match fs_tree::children_for_image(image, parent) {
        Ok(siblings) => siblings,
        Err(error) => {
            tracing::warn!("registry preview could not list the hive's directory: {error:#}");
            return Vec::new();
        }
    };
    let Some(name) = siblings
        .iter()
        .find(|sibling| sibling.id == node_id)
        .map(|sibling| sibling.name.clone())
    else {
        return Vec::new();
    };
    let mut logs = Vec::new();
    for suffix in [".LOG1", ".LOG2"] {
        let wanted = format!("{name}{suffix}");
        let Some(sibling) = siblings.iter().find(|sibling| {
            sibling.kind == NodeKind::File && sibling.name.eq_ignore_ascii_case(&wanted)
        }) else {
            continue;
        };
        match read_whole(session, &sibling.id, "事务日志") {
            Ok(bytes) if !bytes.is_empty() => logs.push(RegistryLog {
                name: sibling.name.clone(),
                bytes,
            }),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!("registry preview skips {}: {}", sibling.name, error.message)
            }
        }
    }
    logs
}

fn cached_hive(
    image: &Arc<EvidenceSession>,
    cache: &mut Option<Arc<RegistrySession>>,
    image_id: &str,
    node_id: &str,
    parent_id: Option<&NodeId>,
) -> Result<Arc<RegistrySession>, AppError> {
    let key = NodeRef::new(image_id, node_id);
    if let Some(entry) = cache.as_ref() {
        if entry.key == key && entry.parent.as_ref() == parent_id {
            return Ok(Arc::clone(entry));
        }
    }
    let mut session = fs_tree::FsSession::new(image);
    let bytes = read_whole(&mut session, node_id, "注册表配置单元")?;
    let logs = transaction_logs(image, &mut session, node_id, parent_id.map(|id| &**id));
    // Drop the previous hive before opening the next one.
    *cache = None;
    let (hive, digest) = RegistryHive::open(bytes, logs).map_err(AppError::from)?;
    let entry = Arc::new(RegistrySession {
        key,
        parent: parent_id.cloned(),
        hive: parking_lot::Mutex::new(hive),
        digest,
        search: AtomicU64::new(0),
    });
    *cache = Some(Arc::clone(&entry));
    Ok(entry)
}

async fn with_hive<T: Send + 'static>(
    state: &State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    command: &'static str,
    work: impl FnOnce(&RegistrySession) -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    let image = loaded_image_app_error(state, &image_id).await?;
    let cache = state.registry_session.clone();
    tokio::task::spawn_blocking(move || {
        let session = {
            let mut guard = cache.blocking_lock();
            cached_hive(&image, &mut guard, &image_id, &node_id, parent_id.as_ref())?
        };
        work(&session)
    })
    .await
    .map_err(|err| AppError::task_panicked(command, err))?
}

/// Opens a hive (or reuses it) and describes it: base block, replayed logs,
/// the keys and values recovered from free cells, and the root key.
/// `parent_id` is the hive's directory, where its transaction logs are.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_registry_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
) -> Result<RegistryDigest, AppError> {
    with_hive(
        &state,
        image_id,
        node_id,
        parent_id,
        "fs_registry_preview",
        |session| Ok(session.digest.clone()),
    )
    .await
}

/// One key's subkeys and values.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_registry_key(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    address: RegistryKeyAddress,
) -> Result<RegistryKeyView, AppError> {
    with_hive(
        &state,
        image_id,
        node_id,
        parent_id,
        "fs_registry_key",
        move |session| session.hive.lock().key(&address).map_err(AppError::from),
    )
    .await
}

/// One value in full, by its position in its key's list.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_registry_value(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    address: RegistryKeyAddress,
    index: u32,
) -> Result<RegistryValueDetail, AppError> {
    with_hive(
        &state,
        image_id,
        node_id,
        parent_id,
        "fs_registry_value",
        move |session| {
            session
                .hive
                .lock()
                .value(&address, index)
                .map_err(AppError::from)
        },
    )
    .await
}

/// Key names, value names and value data containing `query`
/// (case-insensitive), recovered cells included. A newer search of the same
/// hive stops this one, which then returns what it found as incomplete.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_registry_search(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    query: String,
) -> Result<RegistrySearchResult, AppError> {
    with_hive(
        &state,
        image_id,
        node_id,
        parent_id,
        "fs_registry_search",
        move |session| {
            let generation = session.search.fetch_add(1, Ordering::SeqCst) + 1;
            let mut search = RegistrySearch::new(&query).map_err(AppError::from)?;
            loop {
                if session.search.load(Ordering::SeqCst) != generation {
                    return Ok(search.finish(true));
                }
                let done = search
                    .step(&mut session.hive.lock(), SEARCH_STEP_KEYS)
                    .map_err(AppError::from)?;
                if done {
                    return Ok(search.finish(false));
                }
            }
        },
    )
    .await
}
