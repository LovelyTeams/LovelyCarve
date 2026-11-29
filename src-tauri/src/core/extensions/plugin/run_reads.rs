//! The upstream records a run reads (`records.read`). When the run starts,
//! each declared read is pinned to the published runs in its scope that
//! hold the record type (for a trait read: the types implementing the
//! trait); the plugin then pages through them by the result read contract
//! ([`result_read`]), which fails with `SOURCE_CHANGED` once a pinned run
//! is replaced. What the run read, run by run, goes into its audit
//! ([`UpstreamRead`], kept under `$reads` in the run's profile).

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use lovelycarve_plugin::{
    descriptor::{kind_reads, ReadDescriptor, ReadField, ReadScope},
    protocol::{ReadItem, RecordsPage, RecordsRead},
    record::SourceRef,
    schema::{traits, RecordSchema},
    Value,
};
use parking_lot::Mutex;
use rusqlite::Connection;

use super::{PluginError, Result};
use crate::core::{
    analysis::results::{
        record_query::{self, ColumnFilter, MAX_PAGE_LIMIT},
        record_store::UpstreamRead,
        result_read::{self, ReadScope as RowsScope, Resolved, RowsQuery},
    },
    common::error::{ErrorCode, Failure},
};

/// One record type a read sees and the runs pinned for it.
struct PinnedType {
    record_type: String,
    /// Read field (role, for a trait) → the type's field id.
    roles: BTreeMap<String, String>,
    runs: Vec<String>,
}

struct PinnedRead {
    source: String,
    fields: Vec<ReadField>,
    types: Vec<PinnedType>,
}

/// The pinned reads of one run (see the module docs).
pub struct UpstreamReads {
    case_dir: PathBuf,
    image_id: String,
    reads: Vec<PinnedRead>,
    /// Every pinned run, for the audit.
    runs: Vec<UpstreamRead>,
    connection: Mutex<Option<Connection>>,
    /// Records read so far, by run.
    counts: Mutex<HashMap<String, u64>>,
}

/// Why a run of a type was left out of a read.
pub struct SkippedRun {
    pub run_id: String,
    pub reason: String,
}

impl UpstreamReads {
    /// A run that reads nothing.
    pub fn none() -> Self {
        Self {
            case_dir: PathBuf::new(),
            image_id: String::new(),
            reads: Vec::new(),
            runs: Vec::new(),
            connection: Mutex::new(None),
            counts: Mutex::default(),
        }
    }

    /// Pins each of `reads` to the published runs in scope: the runs on
    /// `chain` (the run's target, the target it was found on, `""` for the
    /// evidence), or on every target for a read across the evidence. Runs
    /// whose schema does not fit the read are left out and returned.
    pub fn pin(
        case_dir: &Path,
        image_id: &str,
        reads: &[ReadDescriptor],
        chain: &[String],
    ) -> anyhow::Result<(Self, Vec<SkippedRun>)> {
        let mut pinned = Self {
            case_dir: case_dir.to_owned(),
            image_id: image_id.to_owned(),
            ..Self::none()
        };
        if reads.is_empty() {
            return Ok((pinned, Vec::new()));
        }
        let Some(connection) = record_query::open(case_dir, image_id)? else {
            pinned.reads = reads.iter().map(empty_read).collect();
            return Ok((pinned, Vec::new()));
        };
        let published = result_read::published_types(&connection)?;
        let mut skipped = Vec::new();
        for read in reads {
            let mut types: Vec<PinnedType> = Vec::new();
            for found in &published {
                let in_scope = match read.scope {
                    ReadScope::Target => chain.contains(&found.run.target.id),
                    ReadScope::Evidence => true,
                };
                if !in_scope {
                    continue;
                }
                let Some(roles) = roles_of(read, &found.stored.schema) else {
                    continue;
                };
                if let Err(reason) = fits(read, &found.stored.schema, &roles) {
                    skipped.push(SkippedRun {
                        run_id: found.run.run_id.clone(),
                        reason,
                    });
                    continue;
                }
                let record_type = &found.stored.schema.record_type;
                match types
                    .iter_mut()
                    .find(|known| known.record_type == *record_type)
                {
                    Some(known) => known.runs.push(found.run.run_id.clone()),
                    None => types.push(PinnedType {
                        record_type: record_type.clone(),
                        roles,
                        runs: vec![found.run.run_id.clone()],
                    }),
                }
                if !pinned
                    .runs
                    .iter()
                    .any(|run| run.run_id == found.run.run_id && run.record_type == *record_type)
                {
                    pinned.runs.push(UpstreamRead {
                        record_type: record_type.clone(),
                        run_id: found.run.run_id.clone(),
                        plugin_id: found.run.plugin_id.clone(),
                        plugin_version: found.run.plugin_version.clone(),
                        library_sha256: found.run.library_sha256.clone(),
                        count: 0,
                    });
                }
            }
            pinned.reads.push(PinnedRead {
                source: read.source.clone(),
                fields: read.fields.clone(),
                types,
            });
        }
        Ok((pinned, skipped))
    }

    /// One page of a declared read.
    pub fn page(&self, request: &RecordsRead) -> Result<RecordsPage> {
        let read = self
            .reads
            .iter()
            .find(|read| read.source == request.source)
            .ok_or_else(|| PluginError::Rpc {
                code: "UNDECLARED_READ".to_owned(),
                message: format!(
                    "the analyzer does not declare that it reads {}",
                    request.source
                ),
            })?;
        let (mut index, mut inner) = parse_cursor(request.cursor.as_deref())?;
        let limit = i64::try_from(request.limit)
            .unwrap_or(MAX_PAGE_LIMIT)
            .clamp(1, MAX_PAGE_LIMIT);
        let mut guard = self.connection.lock();
        if guard.is_none() {
            *guard = record_query::open(&self.case_dir, &self.image_id).map_err(store_error)?;
        }
        let Some(connection) = guard.as_ref() else {
            return Ok(RecordsPage::default());
        };
        while let Some(pinned) = read.types.get(index) {
            let filters: Vec<ColumnFilter> = request
                .filters
                .iter()
                .map(|(field, value)| ColumnFilter {
                    column: pinned
                        .roles
                        .get(field)
                        .cloned()
                        .unwrap_or_else(|| field.clone()),
                    values: vec![filter_text(value)],
                })
                .collect();
            let scope = RowsScope {
                record_type: pinned.record_type.clone(),
                runs: pinned.runs.clone(),
                ..RowsScope::default()
            };
            let page = result_read::rows(
                connection,
                &RowsQuery {
                    scope: &scope,
                    keyword: None,
                    filters: &filters,
                    bcp_scope: None,
                    group: None,
                    sort: None,
                    descending: false,
                    limit,
                    cursor: inner.as_deref(),
                },
            )
            .map_err(read_error)?;
            let Resolved::Found(page) = page else {
                index += 1;
                inner = None;
                continue;
            };
            let mut counts = self.counts.lock();
            let items = page
                .items
                .into_iter()
                .map(|item| {
                    *counts.entry(item.run_id.clone()).or_default() += 1;
                    ReadItem {
                        values: read
                            .fields
                            .iter()
                            .map(|field| {
                                let own = pinned.roles.get(&field.id).unwrap_or(&field.id);
                                let value = item.values.get(own).map_or(Value::Nil, json_value);
                                (field.id.clone(), value)
                            })
                            .collect(),
                        sources: item
                            .sources
                            .into_iter()
                            .map(|source| SourceRef {
                                root: source.root,
                                path: source.path,
                                node_id: source.node_id,
                                offset: source.offset,
                                length: source.length,
                                note: source.note,
                            })
                            .collect(),
                        id: item.record_id,
                        run_id: item.run_id,
                        record_type: item.record_type,
                    }
                })
                .collect();
            let cursor = match page.next_cursor {
                Some(next) => Some(format!("{index}|{next}")),
                None if index + 1 < read.types.len() => Some(format!("{}|", index + 1)),
                None => None,
            };
            return Ok(RecordsPage { items, cursor });
        }
        Ok(RecordsPage::default())
    }

    /// The pinned runs and how many records the run read from each.
    pub fn audit(&self) -> Vec<UpstreamRead> {
        let counts = self.counts.lock();
        self.runs
            .iter()
            .map(|run| UpstreamRead {
                count: counts.get(&run.run_id).copied().unwrap_or_default(),
                ..run.clone()
            })
            .collect()
    }
}

fn empty_read(read: &ReadDescriptor) -> PinnedRead {
    PinnedRead {
        source: read.source.clone(),
        fields: read.fields.clone(),
        types: Vec::new(),
    }
}

/// Read field → field id of `schema`, when the read sees the type.
fn roles_of(read: &ReadDescriptor, schema: &RecordSchema) -> Option<BTreeMap<String, String>> {
    match read.trait_name() {
        Some(name) => traits::roles(schema, name),
        None if schema.record_type == read.source => Some(
            read.fields
                .iter()
                .map(|field| (field.id.clone(), field.id.clone()))
                .collect(),
        ),
        None => None,
    }
}

/// Whether the type's fields fit the read: same kinds (or text-like read
/// as text); a missing field only for a trait role the type does not map.
fn fits(
    read: &ReadDescriptor,
    schema: &RecordSchema,
    roles: &BTreeMap<String, String>,
) -> std::result::Result<(), String> {
    for field in &read.fields {
        let stored = roles
            .get(&field.id)
            .and_then(|id| schema.fields.iter().find(|candidate| &candidate.id == id));
        match stored {
            Some(stored) if kind_reads(field.kind, stored.kind) => {}
            Some(stored) => {
                return Err(format!(
                    "{}.{} 是 {}，读取要求 {}",
                    schema.record_type,
                    stored.id,
                    stored.kind.as_str(),
                    field.kind.as_str()
                ))
            }
            None if read.trait_name().is_some() => {}
            None => return Err(format!("{} 没有字段 {}", schema.record_type, field.id)),
        }
    }
    Ok(())
}

fn parse_cursor(cursor: Option<&str>) -> Result<(usize, Option<String>)> {
    let Some(cursor) = cursor else {
        return Ok((0, None));
    };
    let (index, inner) = cursor
        .split_once('|')
        .ok_or_else(|| invalid("invalid cursor"))?;
    let index = index.parse().map_err(|_| invalid("invalid cursor"))?;
    Ok((
        index,
        Some(inner.to_owned()).filter(|inner| !inner.is_empty()),
    ))
}

/// A filter value as the column filter compares it.
fn filter_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.as_str().unwrap_or_default().to_owned(),
        Value::Boolean(flag) => flag.to_string(),
        Value::Nil => String::new(),
        other => other.to_string(),
    }
}

/// A JSON value of a result row as the MessagePack value the plugin reads.
fn json_value(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(flag) => Value::Boolean(*flag),
        serde_json::Value::Number(number) => number
            .as_i64()
            .map(Value::from)
            .or_else(|| number.as_u64().map(Value::from))
            .or_else(|| number.as_f64().map(Value::F64))
            .unwrap_or(Value::Nil),
        serde_json::Value::String(text) => Value::from(text.as_str()),
        serde_json::Value::Array(items) => Value::Array(items.iter().map(json_value).collect()),
        serde_json::Value::Object(entries) => Value::Map(
            entries
                .iter()
                .map(|(key, item)| (Value::from(key.as_str()), json_value(item)))
                .collect(),
        ),
    }
}

fn invalid(message: &str) -> PluginError {
    PluginError::Rpc {
        code: "INVALID_PARAMS".to_owned(),
        message: message.to_owned(),
    }
}

fn store_error(error: anyhow::Error) -> PluginError {
    PluginError::Rpc {
        code: "HOST_STORE_FAILED".to_owned(),
        message: format!("the upstream records could not be read: {error:#}"),
    }
}

/// A read failure; a replaced pinned run reads as `SOURCE_CHANGED`.
fn read_error(error: anyhow::Error) -> PluginError {
    let changed = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<Failure>())
        .any(|failure| failure.code() == ErrorCode::SourceChanged);
    if changed {
        PluginError::Rpc {
            code: "SOURCE_CHANGED".to_owned(),
            message: format!("{error:#}"),
        }
    } else {
        store_error(error)
    }
}
