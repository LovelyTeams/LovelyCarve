//! `sqlite@1`: databases opened read-only through the page-reading SQLite
//! VFS, keyed and probed the way the native SQLite view opens them, with
//! their `-wal`; statements must not write and stop at a time limit or when
//! the run is cancelled; deleted rows come from the view's recovery core.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use lovelycarve_plugin::{
    services::wire::{
        DeletedRow, DeletedRows, SqliteDeleted, SqliteKey as WireKey, SqliteOpen, SqliteOpened,
        SqliteQuery, SqliteRows, MAX_QUERY_ROWS,
    },
    Value,
};
use parking_lot::Mutex;
use rusqlite::{
    types::{Value as SqlValue, ValueRef},
    Connection, ErrorCode as SqlErrorCode,
};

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

/// How long one page of a query may run.
const QUERY_TIME: Duration = Duration::from_secs(120);
/// Encoded bytes one page carries at most (rows beyond follow next page).
const PAGE_BYTES: usize = 4 * 1024 * 1024;

/// An open database. Fields drop in order: the connection before its files.
pub(in crate::core::extensions::plugin::run_context) struct Database {
    connection: Mutex<Connection>,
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

enum QueryError {
    ReadOnly,
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for QueryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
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
            Arc::new(EvidencePages {
                image: Arc::clone(&self.image),
                node_id: file.node_id.clone(),
                size: file.info.size,
            })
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
            connection: Mutex::new(connection),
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
        let connection = database.connection.lock();
        let token = self.cancellation.clone();
        let started = Instant::now();
        connection
            .progress_handler(
                4096,
                Some(move || token.is_cancelled() || started.elapsed() > QUERY_TIME),
            )
            .map_err(|error| rpc("SQLITE_ERROR", error.to_string()))?;
        let rows = self.collect(|| query(&connection, &request));
        if let Err(error) = connection.progress_handler(0, None::<fn() -> bool>) {
            tracing::warn!(handle = %request.handle, "SQLite progress handler not cleared: {error}");
        }
        rows.map_err(|error| match error {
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
        })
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

fn query(
    connection: &Connection,
    request: &SqliteQuery,
) -> std::result::Result<SqliteRows, QueryError> {
    let mut statement = connection.prepare(&request.sql)?;
    if !statement.readonly() {
        return Err(QueryError::ReadOnly);
    }
    let columns: Vec<String> = statement
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let parameters: Vec<SqlValue> = request.params.iter().map(sql_parameter).collect();
    let mut rows = statement.query(rusqlite::params_from_iter(parameters))?;
    let limit = request.limit.clamp(1, MAX_QUERY_ROWS);
    let mut page = SqliteRows {
        columns,
        rows: Vec::new(),
        more: false,
    };
    let mut skipped = 0_u64;
    let mut bytes = 0_usize;
    while let Some(row) = rows.next()? {
        if skipped < request.offset {
            skipped += 1;
            continue;
        }
        if page.rows.len() as u64 == limit || bytes >= PAGE_BYTES {
            page.more = true;
            break;
        }
        let mut values = Vec::with_capacity(page.columns.len());
        for column in 0..page.columns.len() {
            let value = match row.get_ref(column)? {
                ValueRef::Null => Value::Nil,
                ValueRef::Integer(number) => Value::from(number),
                ValueRef::Real(number) => Value::F64(number),
                ValueRef::Text(text) => {
                    bytes += text.len();
                    match std::str::from_utf8(text) {
                        Ok(text) => Value::from(text),
                        Err(_) => Value::Binary(text.to_vec()),
                    }
                }
                ValueRef::Blob(blob) => {
                    bytes += blob.len();
                    Value::Binary(blob.to_vec())
                }
            };
            values.push(value);
        }
        page.rows.push(values);
    }
    Ok(page)
}

fn sql_parameter(value: &Value) -> SqlValue {
    match value {
        Value::Nil => SqlValue::Null,
        Value::Boolean(flag) => SqlValue::Integer(i64::from(*flag)),
        Value::Integer(number) => number.as_i64().map_or(SqlValue::Null, SqlValue::Integer),
        Value::F32(number) => SqlValue::Real(f64::from(*number)),
        Value::F64(number) => SqlValue::Real(*number),
        Value::String(text) => SqlValue::Text(text.as_str().unwrap_or_default().to_owned()),
        Value::Binary(bytes) => SqlValue::Blob(bytes.clone()),
        Value::Array(_) | Value::Map(_) | Value::Ext(..) => SqlValue::Null,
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
