//! Filesystem native-preview IPC for structured file formats rendered in the
//! original-type view.

use std::sync::Arc;

use crate::host::State;

use crate::core::common::ids::{ImageId, NodeId, NodeRef};
use crate::core::filesystem::evidence_session::EvidenceSession;
use crate::core::filesystem::tree::fs_tree;
use crate::core::preview::realm_preview::{self, RealmDigest, RealmRows};
use crate::core::preview::sqlite::sqlite_preview::{
    self, SqliteDigest, SqliteKey, SqliteQueryPage, SqliteRows,
};
use crate::core::preview::sqlite::sqlite_recovery::{self, SqliteRecovery};
use crate::core::preview::vim_swap::{self, VimSwapDigest};
use crate::state::AppState;
use {crate::app::access::loaded_image_app_error, crate::app::error::AppError};

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_sqlite_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    key: Option<SqliteKey>,
) -> Result<SqliteDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    let key = key.unwrap_or_default();
    tokio::task::spawn_blocking(move || -> Result<SqliteDigest, AppError> {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )
        .map_err(AppError::from)?;
        sqlite_preview::preview_session(&session, &key).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_preview", err))?
}

/// Recover deleted records from a SQLite database (and its `-wal` or
/// `-journal`). `key` is the key the browser decrypted an encrypted database
/// with; the pages are decrypted again for carving.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_sqlite_deleted_records(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    key: Option<SqliteKey>,
) -> Result<SqliteRecovery, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let key = key.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        sqlite_recovery::recover(&image, &node_id, parent_id.as_deref(), &key)
            .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_deleted_records", err))?
}

/// One page of a single SQLite table's rows, with optional column sort.
/// Reuses the preview VFS session cached by `fs_sqlite_preview` (or imports it
/// on first call). `order_by` is validated against the table's real columns
/// server-side before it touches SQL. `key` decrypts an encrypted (SQLCipher)
/// database.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_sqlite_table_rows(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    table: String,
    offset: i64,
    limit: i64,
    order_by: Option<String>,
    descending: bool,
    key: Option<SqliteKey>,
) -> Result<SqliteRows, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    let key = key.unwrap_or_default();
    tokio::task::spawn_blocking(move || -> Result<SqliteRows, AppError> {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )
        .map_err(AppError::from)?;
        sqlite_preview::table_rows_for_session(
            &session,
            &key,
            &table,
            offset,
            limit,
            order_by.as_deref(),
            descending,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_table_rows", err))?
}

/// Execute one bounded SELECT against the database in the preview VFS.
#[cfg_attr(feature = "desktop", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn fs_sqlite_query(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    parent_id: Option<NodeId>,
    sql: String,
    parameters: Option<Vec<serde_json::Value>>,
    offset: u32,
    limit: u32,
    key: Option<SqliteKey>,
) -> Result<SqliteQueryPage, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.sqlite_session.clone();
    tokio::task::spawn_blocking(move || {
        let session = sqlite_preview::cached_session(
            &mut cache.blocking_lock(),
            &image,
            &image_id,
            &node_id,
            parent_id.as_deref(),
        )?;
        sqlite_preview::query_session(
            &session,
            &key.unwrap_or_default(),
            &sql,
            parameters.as_deref().unwrap_or_default(),
            offset,
            limit,
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_sqlite_query", err))?
}

/// Realm needs random access to the whole file. A prefix could make pages omitted by the read limit
/// look like actual corruption. A 256 MiB limit covers typical mobile app databases while bounding
/// memory in the native preview.
const REALM_READ_CAP: usize = 256 * 1024 * 1024;

fn realm_bytes_cached(
    image: &Arc<EvidenceSession>,
    cache: &mut Option<crate::state::RealmBytesCache>,
    image_id: &str,
    node_id: &str,
) -> Result<(Arc<[u8]>, u64), AppError> {
    let key = NodeRef::new(image_id, node_id);
    if let Some(entry) = cache.as_ref() {
        if entry.key == key {
            return Ok((entry.bytes.clone(), entry.file_size));
        }
    }

    let mut session = fs_tree::FsSession::new(image);
    let stat = session.file_stat(node_id).map_err(AppError::from)?;
    if stat.size > REALM_READ_CAP as u64 {
        return Err(AppError::resource_limit(format!(
            "Realm 文件大于 {} MiB 原类型预览上限；为避免误读半截数据库，请导出后用专用工具查看。",
            REALM_READ_CAP / (1024 * 1024)
        )));
    }

    let data = session
        .read_file_limited(node_id, REALM_READ_CAP)
        .map_err(AppError::from)?;
    let bytes: Arc<[u8]> = Arc::from(data.into_boxed_slice());
    *cache = Some(crate::state::RealmBytesCache {
        key,
        bytes: bytes.clone(),
        file_size: stat.size,
    });
    Ok((bytes, stat.size))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_realm_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<RealmDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.realm_session.clone();
    tokio::task::spawn_blocking(move || -> Result<RealmDigest, AppError> {
        let (bytes, file_size) = {
            let mut guard = cache.blocking_lock();
            realm_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        realm_preview::preview(bytes, file_size, false).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_realm_preview", err))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_realm_table_rows(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    table_number: usize,
    offset: usize,
    limit: usize,
) -> Result<RealmRows, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.realm_session.clone();
    tokio::task::spawn_blocking(move || -> Result<RealmRows, AppError> {
        let (bytes, _file_size) = {
            let mut guard = cache.blocking_lock();
            realm_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        realm_preview::table_rows(bytes, table_number, offset, limit).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_realm_table_rows", err))?
}

/// Read limit for binary structure parsing. Headers, imports, exports, and version resources are
/// near the start, but section entropy needs section bytes. Read up to 64 MiB and mark larger files
/// as truncated.
const BINARY_READ_CAP: usize = 64 * 1024 * 1024;

/// Parse an evidence file as ELF, Mach-O, PE, or Unix ar by magic bytes for the native preview.
/// Return an explanatory error if the node is not a supported binary.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_binary_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::binary::binfmt::NativeReport, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::binary::binfmt::NativeReport, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            let data = session
                .read_file_limited(&node_id, BINARY_READ_CAP)
                .map_err(AppError::from)?;
            crate::core::preview::binary::binfmt::parse(&data, stat.size.max(data.len() as u64))
                .map_err(AppError::from)
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_binary_preview", err))?
}

/// Read limit for GGUF. The header, metadata, and tensor descriptors are near the start.
/// Vocabularies with hundreds of thousands of tokens typically occupy only a few MiB, and the
/// preview does not read tensor weights. A 64 MiB window leaves ample room.
const GGUF_READ_CAP: usize = 64 * 1024 * 1024;

/// Parse the evidence file's GGUF structure for the native preview. Return an explanatory error for
/// another format.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_gguf_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::gguf::GgufReport, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::gguf::GgufReport, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            let data = session
                .read_file_limited(&node_id, GGUF_READ_CAP)
                .map_err(AppError::from)?;
            crate::core::preview::gguf::parse(&data, stat.size.max(data.len() as u64))
                .map_err(AppError::from)
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_gguf_preview", err))?
}

/// Read the entire property list. A binary plist's offset table and trailer are at the end.
const PLIST_READ_CAP: usize = 64 * 1024 * 1024;

/// Parse a binary `bplist00` or XML property list for a native-preview tree. For an NSKeyedArchiver
/// archive, also return the decoded object graph.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_plist_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::plist_preview::PlistReport, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::plist_preview::PlistReport, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            if stat.size > PLIST_READ_CAP as u64 {
                return Err(AppError::resource_limit(format!(
                    "属性列表大于 {} MiB 原类型预览上限；请导出后用专用工具查看。",
                    PLIST_READ_CAP / (1024 * 1024)
                )));
            }
            let data = session
                .read_file_limited(&node_id, PLIST_READ_CAP)
                .map_err(AppError::from)?;
            if data.len() as u64 != stat.size {
                return Err(AppError::new(
                    crate::core::common::error::ErrorCode::CorruptData,
                    format!("属性列表只读到 {} / {} 字节", data.len(), stat.size),
                ));
            }
            crate::core::preview::plist_preview::parse(&data).map_err(AppError::from)
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_plist_preview", err))?
}

/// ZIP structure read limit. The central directory is at the end, and the file-node read primitive
/// here cannot seek to an offset, so load the archive to locate it. The 128 MiB whole-file limit
/// covers typical forensic archives. A truncated read that cannot reach the central directory
/// returns an error. Member previews reuse the same bytes in `AppState::zip_session`.
const ZIP_READ_CAP: usize = 128 * 1024 * 1024;

/// Per-member decompression limit. A 1 MiB prefix is enough for a text or hex preview and avoids
/// inflating multi-GiB entries into memory.
const ZIP_MEMBER_READ_CAP: usize = 1024 * 1024;

/// Get or populate the single-entry cache of archive bytes for a ZIP node. Return the bytes and a
/// flag indicating truncation at the read limit. Call only within `spawn_blocking` while holding
/// the `zip_session` lock.
fn zip_bytes_cached(
    image: &Arc<EvidenceSession>,
    cache: &mut Option<crate::state::ZipBytesCache>,
    image_id: &str,
    node_id: &str,
) -> Result<(Arc<Vec<u8>>, bool), AppError> {
    let key = NodeRef::new(image_id, node_id);
    if let Some(entry) = cache.as_ref() {
        if entry.key == key {
            return Ok((entry.bytes.clone(), entry.truncated));
        }
    }
    let mut session = fs_tree::FsSession::new(image);
    let stat = session.file_stat(node_id).map_err(AppError::from)?;
    let data = session
        .read_file_limited(node_id, ZIP_READ_CAP)
        .map_err(AppError::from)?;
    let truncated = stat.size > data.len() as u64;
    let bytes = Arc::new(data);
    *cache = Some(crate::state::ZipBytesCache {
        key,
        bytes: bytes.clone(),
        truncated,
    });
    Ok((bytes, truncated))
}

/// Read the ZIP central directory for the native-preview file tree. Return an explanatory error if
/// the node is not a valid ZIP archive.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_zip_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<crate::core::preview::zip_preview::ZipPreview, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.zip_session.clone();
    tokio::task::spawn_blocking(move || -> Result<crate::core::preview::zip_preview::ZipPreview, AppError> {
        // Hold the lock only while getting the bytes, so parsing does not block another preview.
        let (bytes, truncated) = {
            let mut guard = cache.blocking_lock();
            zip_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        match crate::core::preview::zip_preview::parse(&bytes, bytes.len() as u64, truncated) {
            Ok(report) => Ok(report),
            Err(err) if truncated => {
                tracing::warn!("fs_zip_preview truncated parse failed: {err:#}");
                Err(AppError::resource_limit(format!(
                    "压缩包大于 {} MiB 结构解析上限，尾部中央目录不可达，无法读取内部结构；请导出该文件后查看。",
                    ZIP_READ_CAP / (1024 * 1024)
                )))
            }
            Err(err) => Err(AppError::from(err)),
        }
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_zip_preview", err))?
}

/// Decompress up to 1 MiB from a ZIP member for its text or hex preview. Return the raw bytes
/// through `crate::host::Response` as an ArrayBuffer rather than a JSON integer array. Return an
/// explanatory error for directories, symlinks, encrypted members, and unsupported compression
/// methods.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_zip_member_read(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    member_path: String,
    max_bytes: usize,
) -> Result<crate::host::Response, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    let cache = state.zip_session.clone();
    let data = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, AppError> {
        let (bytes, _truncated) = {
            let mut guard = cache.blocking_lock();
            zip_bytes_cached(&image, &mut guard, &image_id, &node_id)?
        };
        crate::core::preview::zip_preview::read_member(
            &bytes,
            &member_path,
            max_bytes.min(ZIP_MEMBER_READ_CAP),
        )
        .map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_zip_member_read", err))??;
    Ok(crate::host::Response::new(data))
}

/// Read limit for CSV and TSV. The table view keeps parsed rows in memory for sorting and
/// statistics, so cap the input at 16 MiB and mark larger files as truncated. `csv_table::MAX_ROWS`
/// caps the result rows separately.
const CSV_READ_CAP: usize = 16 * 1024 * 1024;

/// Parse CSV or TSV in evidence for the native-preview table. Detect the delimiter when `delimiter`
/// is None, empty, or "auto". Otherwise use the supplied delimiter. The frontend calls again when
/// the delimiter changes and owns rendering, search, and sorting.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_csv_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
    delimiter: Option<String>,
) -> Result<crate::core::preview::tables::csv_table::CsvTable, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(
        move || -> Result<crate::core::preview::tables::csv_table::CsvTable, AppError> {
            let mut session = fs_tree::FsSession::new(&image);
            let stat = session.file_stat(&node_id).map_err(AppError::from)?;
            let data = session
                .read_file_limited(&node_id, CSV_READ_CAP)
                .map_err(AppError::from)?;
            let truncated_bytes = stat.size > data.len() as u64;
            let delim =
                crate::core::preview::tables::csv_table::delimiter_from_str(delimiter.as_deref());
            Ok(crate::core::preview::tables::csv_table::parse(
                &data,
                delim,
                truncated_bytes,
            ))
        },
    )
    .await
    .map_err(|err| AppError::task_panicked("fs_csv_preview", err))?
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn fs_vim_swap_preview(
    state: State<'_, AppState>,
    image_id: ImageId,
    node_id: NodeId,
) -> Result<VimSwapDigest, AppError> {
    let image = loaded_image_app_error(&state, &image_id).await?;
    tokio::task::spawn_blocking(move || {
        vim_swap::preview_vim_swap(&image, &node_id).map_err(AppError::from)
    })
    .await
    .map_err(|err| AppError::task_panicked("fs_vim_swap_preview", err))?
}
