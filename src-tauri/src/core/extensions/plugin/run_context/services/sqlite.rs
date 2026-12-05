//! `sqlite@1`: databases opened read-only through the page-reading SQLite
//! VFS, keyed and probed the way the native SQLite view opens them, with
//! their `-wal`; statements must not write and stop at a time limit or when
//! the run is cancelled; deleted rows come from the view's recovery core.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use lovelycarve_plugin::{
    services::wire::{
        DeletedRow, DeletedRows, SqliteDeleted, SqliteKey as WireKey, SqliteOpen, SqliteOpened,
        SqliteQuery, SqliteRows,
    },
    Value,
};
use parking_lot::Mutex;
use rusqlite::ErrorCode as SqlErrorCode;

use super::super::{RegisteredFile, RunContext};
use super::{rpc, source_of, EvidencePages, Handle};
use crate::core::{
    extensions::plugin::{PluginError, Result},
    preview::sqlite::{
        sqlite_preview::{self, SqliteCell, SqliteKey},
        sqlite_reader_vfs::{self, PageSource, Registration},
        sqlite_recovery,
    },
};

mod cursors;

use cursors::{PagedConnection, QueryError};

/// How long one page of a query may run.
const QUERY_TIME: Duration = Duration::from_secs(120);

/// An open database. Fields drop in order: the connection before its files.
pub(in crate::core::extensions::plugin::run_context) struct Database {
    connection: Mutex<PagedConnection>,
    /// Columns the run was warned of: they hold values too large to read.
    oversized: Mutex<HashSet<String>>,
    file: RegisteredFile,
    key: SqliteKey,
    _registration: Registration,
}

fn preview_key(key: Option<&WireKey>) -> SqliteKey {
    match key {
        Some(key) => SqliteKey {
            passphrase: key.passphrase.clone(),
            raw_hex_key: key.raw_key.clone(),
            compatibility: key.compatibility,
            page_size: key.page_size,
            kdf_iter: key.kdf_iter,
        },
        None => SqliteKey::default(),
    }
}

/// An open failure: `SQLITE_LOCKED` when a key is missing or wrong.
fn open_error(error: anyhow::Error) -> PluginError {
    let message = format!("{error:#}");
    let code = if message.starts_with("SQLITE_LOCKED") {
        "SQLITE_LOCKED"
    } else {
        "SQLITE_ERROR"
    };
    rpc(code, message)
}

impl RunContext {
    pub(super) fn sqlite_open(&self, request: SqliteOpen) -> Result<Option<SqliteOpened>> {
        let Some(file) = self.service_file(&request.file)? else {
            return Ok(None);
        };
        let wal = self.sibling(&file, "-wal")?;
        let head = self.read_range(&file, 0, 16)?;
        let head16: Option<[u8; 16]> = head.as_slice().try_into().ok();
        let pages = |file: &RegisteredFile| -> Arc<dyn PageSource> {
            Arc::new(EvidencePages::new(Arc::clone(&self.reads), file))
        };
        let registration = sqlite_reader_vfs::register(pages(&file), wal.as_ref().map(pages))
            .map_err(|error| rpc("HOST_ERROR", format!("{error:#}")))?;
        let key = preview_key(request.key.as_ref());
        let (connection, encrypted) = self
            .collect(|| sqlite_preview::open_service_conn(&registration, head16, &key))
            .map_err(open_error)?;
        let opened = SqliteOpened {
            handle: String::new(),
            encrypted,
            wal: wal.is_some(),
            size: file.info.size,
            source: source_of(&file),
        };
        let handle = self.new_handle(Handle::Sqlite(Arc::new(Database {
            connection: Mutex::new(PagedConnection::new(connection)),
            oversized: Mutex::default(),
            file,
            key,
            _registration: registration,
        })));
        Ok(Some(SqliteOpened { handle, ..opened }))
    }

    fn database(&self, handle: &str) -> Result<Arc<Database>> {
        match self.handle(handle)? {
            Handle::Sqlite(database) => Ok(database),
            Handle::Text(_) | Handle::Registry(_) => {
                Err(rpc("INVALID_HANDLE", "the handle is not a database"))
            }
        }
    }

    pub(super) fn sqlite_query(&self, request: SqliteQuery) -> Result<SqliteRows> {
        let database = self.database(&request.handle)?;
        let mut connection = database.connection.lock();
        let token = self.cancellation.clone();
        let started = Instant::now();
        connection
            .connection()
            .progress_handler(
                4096,
                Some(move || token.is_cancelled() || started.elapsed() > QUERY_TIME),
            )
            .map_err(|error| rpc("SQLITE_ERROR", error.to_string()))?;
        let rows = self.collect(|| connection.page(&request));
        let cleared = connection
            .connection()
            .progress_handler(0, None::<fn() -> bool>);
        if let Err(error) = cleared {
            tracing::warn!(handle = %request.handle, "SQLite progress handler not cleared: {error}");
        }
        let page = rows.map_err(|error| match error {
            QueryError::ReadOnly => {
                rpc("READ_ONLY", "the SQLite service runs read-only statements")
            }
            QueryError::Sql(error)
                if error.sqlite_error_code() == Some(SqlErrorCode::OperationInterrupted) =>
            {
                if self.cancellation.is_cancelled() {
                    rpc("CANCELLED", "the run was cancelled")
                } else {
                    rpc(
                        "QUERY_TIMEOUT",
                        format!(
                            "the statement ran longer than {} seconds",
                            QUERY_TIME.as_secs()
                        ),
                    )
                }
            }
            QueryError::Sql(error) => rpc("SQLITE_ERROR", error.to_string()),
        })?;
        for column in page.oversized {
            let message = format!("{column} 列有过大的值，没有读取");
            if database.oversized.lock().insert(column) {
                let file = &database.file;
                self.host_warning(
                    "VALUE_TOO_LARGE",
                    &message,
                    file.info.view_path.as_deref(),
                    Some(&file.node_id),
                );
            }
        }
        Ok(page.rows)
    }

    pub(super) fn sqlite_deleted(&self, request: SqliteDeleted) -> Result<DeletedRows> {
        let database = self.database(&request.handle)?;
        let recovery = self
            .collect(|| {
                sqlite_recovery::recover(
                    &self.image,
                    &database.file.node_id,
                    database.file.parent_id.as_deref(),
                    &database.key,
                )
            })
            .map_err(|error| rpc("SQLITE_ERROR", format!("{error:#}")))?;
        let rows = recovery
            .records
            .into_iter()
            .filter(|record| {
                request
                    .table
                    .as_deref()
                    .is_none_or(|table| record.table.as_deref() == Some(table))
            })
            .map(|record| DeletedRow {
                origin: serde_json::to_value(record.origin)
                    .ok()
                    .and_then(|origin| origin.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                table: record.table,
                page: record.page,
                offset: record.offset.map(|offset| offset as u64),
                values: record.values.iter().map(cell_value).collect(),
            })
            .collect();
        Ok(DeletedRows {
            rows,
            omitted: recovery.omitted as u64,
        })
    }
}

fn cell_value(cell: &SqliteCell) -> Value {
    match cell {
        SqliteCell::Null => Value::Nil,
        SqliteCell::Integer(number) => Value::from(*number),
        SqliteCell::Real(number) => Value::F64(*number),
        SqliteCell::Text(text) => Value::from(text.as_str()),
        SqliteCell::Blob { size } => {
            Value::Map(vec![(Value::from("size"), Value::from(*size as u64))])
        }
    }
}
