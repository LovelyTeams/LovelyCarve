//! The host services of a run (`sqlite@1`, `text@1`, `plist@1`,
//! `registry@1`): the parsers behind the native file views, served to the
//! plugin. A service opens a file of the run (a path of its view or one of
//! its handles), which joins the run's inputs together with the sidecars
//! read with it (`-wal`, `.LOG1`); every read goes through the run's fault
//! collection, so zero-filled bad sectors count in its audit. Only the
//! services the package declares are served; handles end with the run.

use std::{collections::VecDeque, sync::Arc};

use lovelycarve_plugin::{
    protocol::ViewPath,
    record::SourceRef,
    services::wire::{method, service_of, ServiceFile, ServiceHandle},
    Value,
};
use parking_lot::Mutex;

use super::{
    evidence_reads::{EvidenceReads, ReadOrder},
    RegisteredFile, RunContext,
};
use crate::core::{
    evidence::image::Traced,
    extensions::plugin::{PluginError, Result},
    filesystem::{
        range_read,
        tree::fs_tree::{self, NodeKind},
    },
    preview::{registry::RegistryHive, sqlite::sqlite_reader_vfs::PageSource},
};

mod plist;
mod registry;
mod sqlite;
mod text;

/// An open service handle.
pub(super) enum Handle {
    Sqlite(Arc<sqlite::Database>),
    Text(Arc<Mutex<text::TextState>>),
    Registry(Arc<Mutex<RegistryHive>>),
}

/// The id a service call reaches its run by: the handle it names, else the
/// view or file it opens (all start with the run id).
pub fn route(params: &Value) -> Option<String> {
    let Value::Map(pairs) = params else {
        return None;
    };
    let get = |pairs: &[(Value, Value)], key: &str| {
        pairs
            .iter()
            .find_map(|(name, item)| (name.as_str() == Some(key)).then_some(item))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    if let Some(handle) = get(pairs, "handle") {
        return Some(handle);
    }
    let file = pairs
        .iter()
        .find_map(|(name, item)| (name.as_str() == Some("file")).then_some(item))?;
    let Value::Map(file) = file else {
        return None;
    };
    get(file, "file_id").or_else(|| get(file, "view_id"))
}

fn decode<T: for<'de> serde::Deserialize<'de>>(params: Value) -> Result<T> {
    lovelycarve_plugin::protocol::from_value(params).map_err(|error| PluginError::Rpc {
        code: "INVALID_PARAMS".to_owned(),
        message: error.message,
    })
}

fn encode<T: serde::Serialize>(payload: &T) -> Result<Value> {
    lovelycarve_plugin::protocol::to_value(payload).map_err(|error| PluginError::Rpc {
        code: "HOST_ERROR".to_owned(),
        message: error.message,
    })
}

pub(super) fn rpc(code: &str, message: impl Into<String>) -> PluginError {
    PluginError::Rpc {
        code: code.to_owned(),
        message: message.into(),
    }
}

/// The file as a record source.
pub(super) fn source_of(file: &RegisteredFile) -> SourceRef {
    SourceRef {
        root: file.info.root.clone(),
        path: file.info.root_path.clone(),
        node_id: Some(file.node_id.clone()),
        ..SourceRef::default()
    }
}

/// Bytes read at once for a database: SQLite asks for one page at a time.
const PAGE_BLOCK: u64 = 64 * 1024;
/// Blocks kept per database file.
const PAGE_BLOCKS: usize = 32;

/// A file of the evidence as the SQLite reader VFS reads it. Reads run inside
/// the query's fault collection.
pub(super) struct EvidencePages {
    reads: Arc<EvidenceReads>,
    node_id: String,
    size: u64,
    /// The blocks read last, the latest first.
    blocks: Mutex<VecDeque<(u64, Traced<Vec<u8>>)>>,
}

impl EvidencePages {
    fn new(reads: Arc<EvidenceReads>, file: &RegisteredFile) -> Self {
        Self {
            reads,
            node_id: file.node_id.clone(),
            size: file.info.size,
            blocks: Mutex::default(),
        }
    }
}

impl PageSource for EvidencePages {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<usize> {
        let start = offset / PAGE_BLOCK * PAGE_BLOCK;
        if offset >= self.size || buffer.is_empty() {
            return Ok(0);
        }
        let mut blocks = self.blocks.lock();
        match blocks.iter().position(|(block, _)| *block == start) {
            Some(0) => {}
            Some(index) => {
                if let Some(block) = blocks.remove(index) {
                    blocks.push_front(block);
                }
            }
            None => {
                let block = Traced::read(|| {
                    self.reads.read(
                        &self.node_id,
                        self.size,
                        start,
                        PAGE_BLOCK as usize,
                        ReadOrder::Random,
                    )
                })
                .map_err(|error| std::io::Error::other(format!("{error:#}")))?;
                blocks.truncate(PAGE_BLOCKS - 1);
                blocks.push_front((start, block));
            }
        }
        // A read ends with its block; the VFS asks for the rest.
        Ok(blocks.front().map_or(0, |(_, block)| {
            range_read::copy_at(block.get(), offset - start, buffer)
        }))
    }
}

impl RunContext {
    /// Serves one service call (see the module docs).
    pub fn service(&self, method: &str, params: Value) -> Result<Value> {
        let service = service_of(method).ok_or_else(|| {
            rpc(
                "METHOD_NOT_FOUND",
                format!("host method {method} is not available"),
            )
        })?;
        if !self.declared_services.contains(service) {
            return Err(rpc(
                "SERVICE_NOT_DECLARED",
                format!("the package does not declare {service} (Plugin::uses)"),
            ));
        }
        self.check_cancelled()?;
        match method {
            method::SQLITE_OPEN => encode(&self.sqlite_open(decode(params)?)?),
            method::SQLITE_QUERY => encode(&self.sqlite_query(decode(params)?)?),
            method::SQLITE_DELETED => encode(&self.sqlite_deleted(decode(params)?)?),
            method::TEXT_OPEN => encode(&self.text_open(decode(params)?)?),
            method::TEXT_LINES => encode(&self.text_lines(decode(params)?)?),
            method::PLIST_READ => encode(&self.plist_read(decode(params)?)?),
            method::REGISTRY_OPEN => encode(&self.registry_open(decode(params)?)?),
            method::REGISTRY_KEY => encode(&self.registry_key(decode(params)?)?),
            method::SQLITE_CLOSE | method::TEXT_CLOSE | method::REGISTRY_CLOSE => {
                let request: ServiceHandle = decode(params)?;
                self.service_handles.lock().remove(&request.handle);
                Ok(Value::Nil)
            }
            other => Err(rpc(
                "METHOD_NOT_FOUND",
                format!("host method {other} is not available"),
            )),
        }
    }

    /// The file a service opens, registered as a run input; `None` when its
    /// path does not exist.
    fn service_file(&self, file: &ServiceFile) -> Result<Option<RegisteredFile>> {
        if let Some(file_id) = &file.file_id {
            return self.file(file_id).map(Some);
        }
        let (Some(view_id), Some(path)) = (&file.view_id, &file.path) else {
            return Err(rpc(
                "INVALID_PARAMS",
                "a service opens a view path or a file",
            ));
        };
        let opened = self.view_open(&ViewPath {
            view_id: view_id.clone(),
            path: path.clone(),
        })?;
        match opened {
            Some(info) => self.file(&info.file_id).map(Some),
            None => Ok(None),
        }
    }

    /// The sibling `<name><suffix>` of a service file (`-wal`, `.LOG1`),
    /// registered as an input too; `None` when there is none.
    fn sibling(&self, file: &RegisteredFile, suffix: &str) -> Result<Option<RegisteredFile>> {
        if let (Some(view_path), Some(view)) = (&file.info.view_path, &self.view) {
            let opened = self.view_open(&ViewPath {
                view_id: view.id().to_owned(),
                path: format!("{view_path}{suffix}"),
            })?;
            return match opened {
                Some(info) => self.file(&info.file_id).map(Some),
                None => Ok(None),
            };
        }
        let Some(parent) = &file.parent_id else {
            return Ok(None);
        };
        let wanted = format!("{}{suffix}", file.info.name);
        let children = self
            .collect(|| fs_tree::children_for_image(&self.image, parent))
            .map_err(|error| rpc("FILE_UNAVAILABLE", format!("{error:#}")))?;
        let Some(node) = children
            .into_iter()
            .find(|child| child.kind == NodeKind::File && child.name == wanted)
        else {
            return Ok(None);
        };
        let info = self.register_node(
            &node,
            None,
            file.info.root.clone(),
            file.info
                .root_path
                .as_ref()
                .map(|path| format!("{path}{suffix}")),
        )?;
        self.file(&info.file_id).map(Some)
    }

    /// The whole of `file`, refused above `cap` bytes.
    fn read_whole(&self, file: &RegisteredFile, cap: u64) -> Result<Vec<u8>> {
        if file.info.size > cap {
            return Err(PluginError::ResourceLimit(format!(
                "{} is {} bytes; the service reads at most {cap}",
                file.info.name, file.info.size
            )));
        }
        let bytes = self.read_range(file, 0, file.info.size)?;
        if bytes.len() as u64 != file.info.size {
            return Err(rpc(
                "FILE_READ_FAILED",
                format!("{} was read short", file.info.name),
            ));
        }
        Ok(bytes)
    }

    fn new_handle(&self, handle: Handle) -> String {
        let id = self.issue('s');
        self.service_handles.lock().insert(id.clone(), handle);
        id
    }

    fn handle(&self, id: &str) -> Result<Handle> {
        let handles = self.service_handles.lock();
        match handles.get(id) {
            Some(Handle::Sqlite(database)) => Ok(Handle::Sqlite(Arc::clone(database))),
            Some(Handle::Text(text)) => Ok(Handle::Text(Arc::clone(text))),
            Some(Handle::Registry(hive)) => Ok(Handle::Registry(Arc::clone(hive))),
            None => Err(rpc(
                "INVALID_HANDLE",
                "the handle does not belong to this run",
            )),
        }
    }
}
