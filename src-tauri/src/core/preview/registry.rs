//! Windows registry hives in the native view, read with the vendored notatin:
//! the key tree and its values, a dirty hive with its transaction logs
//! replayed, and the keys and values recovered from free cells.
//!
//! notatin hangs every key and value it recovers from free space under the
//! root, since such cells no longer say which key listed them. The view keeps
//! them apart: recovered keys with the location their parent links still name,
//! and recovered values on their own.

mod cells;
mod header;
mod search;
#[cfg(test)]
pub(crate) mod tests;
mod value;

use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Context, Result};
use notatin::cell_key_node::CellKeyNode;
use notatin::cell_key_value::CellKeyValue;
use notatin::parser::Parser;
use notatin::parser_builder::ParserBuilder;
use serde::{Deserialize, Serialize};

use crate::core::common::error::Failure;
use crate::core::preview::filetime;
pub use search::{RegistryMatch, RegistrySearch, RegistrySearchHit, RegistrySearchResult};
pub use value::{RegistryValueDetail, RegistryValueRow, TypedData, TypedValue};

/// Subkeys one key listing holds.
pub const MAX_SUBKEYS: usize = 20_000;
/// Recovered keys the digest lists.
const MAX_DELETED_KEYS: usize = 20_000;
/// Warnings the digest lists.
const MAX_WARNINGS: usize = 100;

/// A transaction log file found beside the hive.
pub struct RegistryLog {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Which key a listing or value belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RegistryKeyAddress {
    /// A key of the tree, by its path below the root (`""` is the root).
    Key { path: String },
    /// A deleted key in the deleted list of the key at `parent`, by the file
    /// offset of its cell.
    Deleted { parent: String, offset: u64 },
    /// The values recovered from free cells, which no key lists any more.
    DeletedValues,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistrySubkey {
    pub name: String,
    pub address: RegistryKeyAddress,
    pub last_written: Option<String>,
    pub subkeys: u32,
    pub values: u32,
    pub deleted: bool,
    /// For a recovered key: the path of the key that listed it, as its parent
    /// links name it.
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryKeyView {
    pub address: RegistryKeyAddress,
    pub name: String,
    /// Path below the root.
    pub path: String,
    pub last_written: Option<String>,
    pub deleted: bool,
    pub location: Option<String>,
    pub subkeys: Vec<RegistrySubkey>,
    pub subkeys_truncated: bool,
    pub values: Vec<RegistryValueRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryDigest {
    pub file_size: u64,
    /// Format version, `major.minor`.
    pub version: String,
    /// The path the hive was loaded from, as its base block keeps it.
    pub file_name: String,
    pub root_name: String,
    pub last_written: Option<String>,
    pub primary_sequence: u32,
    pub secondary_sequence: u32,
    /// The hive file was not flushed cleanly.
    pub dirty: bool,
    pub checksum_ok: bool,
    /// Transaction logs replayed into the view.
    pub transaction_logs: Vec<String>,
    pub deleted_keys: Vec<RegistrySubkey>,
    pub deleted_keys_truncated: bool,
    pub deleted_values: u64,
    pub warnings: Vec<String>,
    pub root: RegistryKeyView,
}

/// A key with typed values ([`RegistryHive::typed_key`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedKey {
    pub name: String,
    pub last_written: Option<String>,
    pub subkeys: Vec<String>,
    pub values: Vec<TypedValue>,
}

/// An opened hive.
pub struct RegistryHive {
    parser: Parser,
    root_name: String,
    /// Locations of the recovered keys under the root, by cell offset.
    locations: Vec<(u64, Option<String>)>,
    deleted_values: Vec<CellKeyValue>,
}

/// Whether to recover keys and values from free cells.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recovery {
    FreeCells,
    Skip,
}

fn build(bytes: &Arc<[u8]>, logs: &[RegistryLog], recovery: Recovery) -> Result<Parser> {
    let mut builder = ParserBuilder::from_file(Cursor::new(Arc::clone(bytes)));
    builder.recover_deleted(recovery == Recovery::FreeCells);
    for log in logs {
        builder.with_transaction_log(Cursor::new(log.bytes.clone()));
    }
    builder
        .build()
        .context(Failure::corrupt("注册表配置单元无法解析"))
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}\\{name}")
    }
}

fn last_written(key: &CellKeyNode) -> Option<String> {
    let ticks = key.detail.last_key_written_date_and_time();
    (ticks != 0).then(|| filetime::iso_u64(ticks)).flatten()
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl RegistryHive {
    /// Opens a hive and describes it. `logs` (its `.LOG1` / `.LOG2`) are
    /// replayed when its base block says it was not flushed cleanly; logs that
    /// cannot be replayed are left out with a warning.
    pub fn open(bytes: Vec<u8>, logs: Vec<RegistryLog>) -> Result<(Self, RegistryDigest)> {
        let base = header::parse(&bytes)?;
        anyhow::ensure!(
            base.file_type == 0,
            Failure::unsupported("这是注册表事务日志，不是配置单元")
        );
        let file_size = bytes.len() as u64;
        let bytes: Arc<[u8]> = Arc::from(bytes.into_boxed_slice());
        let logs = if base.dirty() || !base.checksum_ok {
            logs
        } else {
            Vec::new()
        };
        let mut warnings = Vec::new();
        let mut opened = None;
        if !logs.is_empty() {
            match build(&bytes, &logs, Recovery::FreeCells) {
                Ok(parser) => {
                    opened = Some((parser, logs.iter().map(|log| log.name.clone()).collect()));
                }
                Err(error) => warnings.push(format!("事务日志无法回放：{error:#}")),
            }
        }
        if opened.is_none() {
            match build(&bytes, &[], Recovery::FreeCells) {
                Ok(parser) => opened = Some((parser, Vec::new())),
                Err(error) => warnings.push(format!("已删除的键和值无法恢复：{error:#}")),
            }
        }
        let (mut parser, replayed): (Parser, Vec<String>) = match opened {
            Some(opened) => opened,
            None => (build(&bytes, &[], Recovery::Skip)?, Vec::new()),
        };
        // notatin says when it applied the logs; otherwise none applied.
        let replayed = if parser.get_parse_logs().get().is_some_and(|logs| {
            logs.iter()
                .any(|log| log.text.starts_with("Applied transaction log"))
        }) {
            replayed
        } else {
            Vec::new()
        };
        if let Some(logs) = parser.get_parse_logs().get() {
            for log in logs.iter().take(MAX_WARNINGS) {
                if !log.text.starts_with("Applied transaction log") {
                    warnings.push(log.text.clone());
                }
            }
        }

        let root = parser
            .get_root_key()
            .context(Failure::corrupt("注册表根键无法读取"))?
            .context(Failure::corrupt("注册表没有根键"))?;
        let locations = root
            .deleted_keys
            .iter()
            .map(|key| {
                let location = key
                    .cell_state
                    .is_deleted_primary_file()
                    .then(|| {
                        let parent = key.detail.parent_key_offset_relative();
                        u32::try_from(parent)
                            .ok()
                            .and_then(|parent| cells::parent_path(&bytes, parent))
                    })
                    .flatten();
                (key.file_offset_absolute as u64, location)
            })
            .collect();
        let deleted_values = root
            .value_iter()
            .filter(|value| value.cell_state.is_deleted_primary_file())
            .collect();
        let mut hive = Self {
            parser,
            root_name: root.key_name.clone(),
            locations,
            deleted_values,
        };
        let root_view = hive.key(&RegistryKeyAddress::Key {
            path: String::new(),
        })?;
        let mut deleted_keys: Vec<RegistrySubkey> = root
            .deleted_keys
            .iter()
            .filter(|key| key.cell_state.is_deleted_primary_file())
            .map(|key| hive.deleted_row(key, ""))
            .collect();
        deleted_keys.sort_by_cached_key(|key| key.name.to_lowercase());
        let deleted_keys_truncated = deleted_keys.len() > MAX_DELETED_KEYS;
        deleted_keys.truncate(MAX_DELETED_KEYS);
        let digest = RegistryDigest {
            file_size,
            version: format!("{}.{}", base.major_version, base.minor_version),
            file_name: base.file_name.clone(),
            root_name: hive.root_name.clone(),
            last_written: base.last_written.clone(),
            primary_sequence: base.primary_sequence,
            secondary_sequence: base.secondary_sequence,
            dirty: base.dirty(),
            checksum_ok: base.checksum_ok,
            transaction_logs: replayed,
            deleted_keys,
            deleted_keys_truncated,
            deleted_values: hive.deleted_values.len() as u64,
            warnings,
            root: root_view,
        };
        Ok((hive, digest))
    }

    fn location(&self, key: &CellKeyNode) -> Option<String> {
        self.locations
            .iter()
            .find(|(offset, _)| *offset == key.file_offset_absolute as u64)
            .and_then(|(_, location)| location.clone())
    }

    fn deleted_row(&self, key: &CellKeyNode, parent: &str) -> RegistrySubkey {
        RegistrySubkey {
            name: key.key_name.clone(),
            address: RegistryKeyAddress::Deleted {
                parent: parent.to_owned(),
                offset: key.file_offset_absolute as u64,
            },
            last_written: last_written(key),
            subkeys: 0,
            values: count(key.value_iter().count()),
            deleted: true,
            location: if parent.is_empty() {
                self.location(key)
            } else {
                Some(parent.to_owned())
            },
        }
    }

    /// The allocated key at `path`, read with its deleted keys and values.
    fn allocated(&mut self, path: &str) -> Result<CellKeyNode> {
        let missing = || Failure::not_found(format!("注册表键不存在：{path}"));
        let root = self
            .parser
            .get_root_key()
            .context(Failure::corrupt("注册表根键无法读取"))?
            .with_context(missing)?;
        if path.is_empty() {
            return Ok(root);
        }
        let (parent_path, name) = path.rsplit_once('\\').unwrap_or(("", path));
        let mut parent = if parent_path.is_empty() {
            root
        } else {
            self.parser
                .get_key(parent_path, false)
                .context(Failure::corrupt("注册表键无法读取"))?
                .with_context(missing)?
        };
        let children = parent.read_sub_keys(&mut self.parser);
        let exact = children.iter().position(|child| child.key_name == name);
        let position = exact
            .or_else(|| {
                children
                    .iter()
                    .position(|child| child.key_name.eq_ignore_ascii_case(name))
            })
            .with_context(missing)?;
        children.into_iter().nth(position).with_context(missing)
    }

    /// The values a key's list shows: the root's recovered values are listed
    /// apart, under [`RegistryKeyAddress::DeletedValues`].
    fn listed_values(key: &CellKeyNode, root: bool) -> Vec<CellKeyValue> {
        key.value_iter()
            .filter(|value| !(root && value.cell_state.is_deleted_primary_file()))
            .collect()
    }

    fn deleted_key(&mut self, parent: &str, offset: u64) -> Result<CellKeyNode> {
        let holder = self.allocated(parent)?;
        holder
            .deleted_keys
            .into_iter()
            .find(|key| key.file_offset_absolute as u64 == offset)
            .with_context(|| Failure::not_found(format!("已删除的键不存在：0x{offset:x}")))
    }

    /// A key's subkeys and values.
    pub fn key(&mut self, address: &RegistryKeyAddress) -> Result<RegistryKeyView> {
        match address {
            RegistryKeyAddress::Key { path } => {
                let mut key = self.allocated(path)?;
                let root = path.is_empty();
                let values = Self::listed_values(&key, root)
                    .iter()
                    .enumerate()
                    .map(|(index, value)| value::row(count(index), value))
                    .collect();
                let children = key.read_sub_keys(&mut self.parser);
                let mut subkeys: Vec<RegistrySubkey> = children
                    .iter()
                    .map(|child| RegistrySubkey {
                        name: child.key_name.clone(),
                        address: RegistryKeyAddress::Key {
                            path: join(path, &child.key_name),
                        },
                        last_written: last_written(child),
                        subkeys: child
                            .detail
                            .number_of_sub_keys()
                            .saturating_add(count(child.deleted_keys.len())),
                        values: child.detail.number_of_key_values(),
                        deleted: false,
                        location: None,
                    })
                    .collect();
                // Keys a transaction log deleted stay with their parent; the
                // root's recovered keys are listed apart.
                subkeys.extend(
                    key.deleted_keys
                        .iter()
                        .filter(|deleted| !(root && deleted.cell_state.is_deleted_primary_file()))
                        .map(|deleted| self.deleted_row(deleted, path)),
                );
                let subkeys_truncated = subkeys.len() > MAX_SUBKEYS;
                subkeys.truncate(MAX_SUBKEYS);
                Ok(RegistryKeyView {
                    address: address.clone(),
                    name: if root {
                        self.root_name.clone()
                    } else {
                        key.key_name.clone()
                    },
                    path: path.clone(),
                    last_written: last_written(&key),
                    deleted: false,
                    location: None,
                    subkeys,
                    subkeys_truncated,
                    values,
                })
            }
            RegistryKeyAddress::Deleted { parent, offset } => {
                let key = self.deleted_key(parent, *offset)?;
                let location = if parent.is_empty() {
                    self.location(&key)
                } else {
                    Some(parent.clone())
                };
                let values = key
                    .value_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        let mut row = value::row(count(index), &value);
                        row.deleted = true;
                        row
                    })
                    .collect();
                Ok(RegistryKeyView {
                    address: address.clone(),
                    name: key.key_name.clone(),
                    path: location.as_deref().map_or_else(
                        || key.key_name.clone(),
                        |location| join(location, &key.key_name),
                    ),
                    last_written: last_written(&key),
                    deleted: true,
                    location,
                    subkeys: Vec::new(),
                    subkeys_truncated: false,
                    values,
                })
            }
            RegistryKeyAddress::DeletedValues => Ok(RegistryKeyView {
                address: address.clone(),
                name: String::new(),
                path: String::new(),
                last_written: None,
                deleted: true,
                location: None,
                subkeys: Vec::new(),
                subkeys_truncated: false,
                values: self
                    .deleted_values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| value::row(count(index), value))
                    .collect(),
            }),
        }
    }

    /// The allocated key at `path` (below the root, `\`-separated, matched
    /// case-insensitively), with its values' data typed and its subkeys'
    /// names: what the registry service serves.
    pub fn typed_key(&mut self, path: &str) -> Result<TypedKey> {
        let mut key = self.allocated(path)?;
        let values = Self::listed_values(&key, path.is_empty())
            .iter()
            .map(value::typed)
            .collect();
        let subkeys = key
            .read_sub_keys(&mut self.parser)
            .iter()
            .map(|child| child.key_name.clone())
            .collect();
        Ok(TypedKey {
            name: if path.is_empty() {
                self.root_name.clone()
            } else {
                key.key_name.clone()
            },
            last_written: last_written(&key),
            subkeys,
            values,
        })
    }

    /// One value of a key in full, by its position in the key's list.
    pub fn value(
        &mut self,
        address: &RegistryKeyAddress,
        index: u32,
    ) -> Result<RegistryValueDetail> {
        let missing = || Failure::not_found(format!("注册表值 {index} 不存在"));
        let (value, deleted_key) = match address {
            RegistryKeyAddress::Key { path } => {
                let key = self.allocated(path)?;
                let value = Self::listed_values(&key, path.is_empty())
                    .into_iter()
                    .nth(index as usize)
                    .with_context(missing)?;
                (value, false)
            }
            RegistryKeyAddress::Deleted { parent, offset } => {
                let key = self.deleted_key(parent, *offset)?;
                let value = key.value_iter().nth(index as usize).with_context(missing)?;
                (value, true)
            }
            RegistryKeyAddress::DeletedValues => (
                self.deleted_values
                    .get(index as usize)
                    .cloned()
                    .with_context(missing)?,
                false,
            ),
        };
        let mut detail = value::detail(&value);
        detail.deleted |= deleted_key;
        Ok(detail)
    }
}
