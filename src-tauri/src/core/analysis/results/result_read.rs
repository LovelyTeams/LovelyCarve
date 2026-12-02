//! The results read contract, shared by the desktop result tree and the
//! CLI `results` commands.
//!
//! Records are addressed by record type within one evidence item, narrowed
//! to a target and an analyzer when asked, and resolve to the runs
//! published now. A record type several runs produced — one per target, or
//! one per analyzer that emits it — reads as one table: the union of those
//! runs under the newest run's columns, older schemas mapped field by field
//! (same id and kind; other fields read as empty). Pages continue through a
//! keyset cursor that carries the runs the read started on; once one of
//! them is replaced, the read fails with `sourceChanged` instead of mixing
//! two publications. A run that declared the type but emitted none reads as
//! zero records with its run; a type no published run declared is
//! [`Resolved::NotProduced`].
//!
//! Published runs never change, so reading needs `records.db` alone: no
//! case process lock and no evidence.

use base64::Engine as _;
use lovelycarve_plugin::schema::RecordSchema;
use rusqlite::{types::Value as SqlValue, Connection, OptionalExtension, ToSql};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::core::{
    analysis::results::{
        models::{BcpRecordScope, MessageLayout, PropertyLayout, RecordColumn},
        record_groups,
        record_query::{
            self, record_filter, ColumnFilter, PublishedRun, RunRecordType, Scope, StoredRecord,
            MAX_PAGE_LIMIT,
        },
        record_store::{column_json, select_value, sort_column, table_name, RunTarget},
    },
    common::error::Failure,
};

/// The cursor format this build writes and reads.
const CURSOR_VERSION: u8 = 1;

/// What a read says about one run it covers.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadRun {
    pub run_id: String,
    /// `<plugin id>/<analyzer>`.
    pub analyzer: String,
    pub analyzer_name: String,
    pub plugin_version: String,
    pub target: RunTarget,
    /// The run's records of the type read.
    pub record_count: u64,
    pub warning_count: u64,
    pub synthetic_bytes: u64,
    /// An upstream run this run read has since been replaced ("Dependency updated").
    pub stale: bool,
    pub published_at: String,
}

impl ReadRun {
    fn of(run: &PublishedRun, record_count: u64) -> Self {
        Self {
            run_id: run.run_id.clone(),
            analyzer: format!("{}/{}", run.plugin_id, run.analyzer),
            analyzer_name: run.analyzer_name.clone(),
            plugin_version: run.plugin_version.clone(),
            target: run.target.clone(),
            record_count,
            warning_count: run.warning_count,
            synthetic_bytes: run.synthetic_bytes,
            stale: run.stale,
            published_at: run.published_at.clone(),
        }
    }
}

/// One published run and one record type it declared.
#[derive(Clone, Debug, PartialEq)]
pub struct ScopeRun {
    pub run: PublishedRun,
    pub stored: RunRecordType,
}

/// One record type one published run declared: a row of `results ls`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultEntry {
    pub record_type: String,
    pub label: String,
    pub category: String,
    pub count: u64,
    /// Records the type's deletion flag marks; `None` without one.
    pub deleted: Option<u64>,
    pub run: ReadRun,
}

/// Every record type of every published run, those without records
/// included, ordered by target, category, record type and run.
pub fn published_types(connection: &Connection) -> anyhow::Result<Vec<ScopeRun>> {
    let mut found = Vec::new();
    for run in record_query::published_runs(connection)? {
        for stored in record_query::declared_record_types(connection, &run.run_id)? {
            found.push(ScopeRun {
                run: run.clone(),
                stored,
            });
        }
    }
    found.sort_by(|left, right| {
        (
            &left.run.target.label,
            &left.run.target.id,
            &left.run.category,
            &left.stored.schema.record_type,
            &left.run.run_id,
        )
            .cmp(&(
                &right.run.target.label,
                &right.run.target.id,
                &right.run.category,
                &right.stored.schema.record_type,
                &right.run.run_id,
            ))
    });
    Ok(found)
}

/// The rows of `results ls` ([`published_types`] with deletion counts).
pub fn entries(connection: &Connection) -> anyhow::Result<Vec<ResultEntry>> {
    published_types(connection)?
        .into_iter()
        .map(|found| {
            Ok(ResultEntry {
                deleted: record_groups::deleted_count(
                    connection,
                    &found.run.run_id,
                    &found.stored,
                )?,
                record_type: found.stored.schema.record_type.clone(),
                label: found.stored.schema.label.clone(),
                category: found.run.category.clone(),
                count: found.stored.record_count,
                run: ReadRun::of(&found.run, found.stored.record_count),
            })
        })
        .collect()
}

/// Which records a read covers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadScope {
    pub record_type: String,
    /// A target id: a system id, a file's node id, `""` for the whole
    /// evidence.
    pub target: Option<String>,
    /// `<plugin id>/<analyzer>`, or an analyzer id alone.
    pub analyzer: Option<String>,
    /// Only these runs (`--run`); each must still be published and declare
    /// the type. Target and analyzer do not narrow them further.
    pub runs: Vec<String>,
}

/// The runs a scope resolves to.
#[derive(Clone, Debug, PartialEq)]
pub enum Resolved<T> {
    /// What was read.
    Found(T),
    /// No published run in scope declared the record type.
    NotProduced,
}

/// The published runs `scope` covers that declared its record type, oldest
/// publication first. Fails with `sourceChanged` for a pinned run its job
/// has replaced, and with `notFound` for an unknown pinned run or one
/// without the type.
pub fn resolve(
    connection: &Connection,
    scope: &ReadScope,
) -> anyhow::Result<Resolved<Vec<ScopeRun>>> {
    let runs: Vec<PublishedRun> = if scope.runs.is_empty() {
        record_query::published_runs(connection)?
            .into_iter()
            .filter(|run| {
                scope
                    .target
                    .as_deref()
                    .is_none_or(|target| run.target.id == target)
                    && scope
                        .analyzer
                        .as_deref()
                        .is_none_or(|analyzer| names_analyzer(run, analyzer))
            })
            .collect()
    } else {
        scope
            .runs
            .iter()
            .map(|run_id| pinned_run(connection, run_id))
            .collect::<anyhow::Result<_>>()?
    };
    let mut found = Vec::new();
    for run in runs {
        let stored = record_query::declared_record_types(connection, &run.run_id)?
            .into_iter()
            .find(|stored| stored.schema.record_type == scope.record_type);
        match stored {
            Some(stored) => found.push(ScopeRun { run, stored }),
            None if !scope.runs.is_empty() => anyhow::bail!(Failure::not_found(format!(
                "运行 {} 没有记录类型 {}",
                run.run_id, scope.record_type
            ))),
            None => {}
        }
    }
    found.sort_by(|left, right| {
        (&left.run.published_at, &left.run.run_id)
            .cmp(&(&right.run.published_at, &right.run.run_id))
    });
    Ok(if found.is_empty() {
        Resolved::NotProduced
    } else {
        Resolved::Found(found)
    })
}

/// Whether `analyzer` (`<plugin>/<analyzer>` or an analyzer id) names the
/// run's analyzer.
fn names_analyzer(run: &PublishedRun, analyzer: &str) -> bool {
    match analyzer.split_once('/') {
        Some((plugin, id)) => run.plugin_id == plugin && run.analyzer == id,
        None => run.analyzer == analyzer,
    }
}

/// A pinned run, still published.
fn pinned_run(connection: &Connection, run_id: &str) -> anyhow::Result<PublishedRun> {
    if let Some(run) = record_query::published_run(connection, run_id)? {
        return Ok(run);
    }
    let job: Option<(String, String)> = connection
        .query_row(
            "SELECT job_key, state FROM run WHERE run_id = ?1",
            [run_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((job_key, _state)) = job else {
        anyhow::bail!(Failure::not_found(format!("没有运行 {run_id}")));
    };
    let current: Option<String> = connection
        .query_row(
            "SELECT run_id FROM run WHERE job_key = ?1 AND state = 'published'",
            [&job_key],
            |row| row.get(0),
        )
        .optional()?;
    anyhow::bail!(Failure::source_changed(match current {
        Some(current) => format!("运行 {run_id} 已被同一作业的运行 {current} 替换；请重新读取"),
        None => format!("运行 {run_id} 已不再发布，它的作业现在没有已发布的运行"),
    }))
}

/// The newest published schema of `record_type`.
pub fn schema(connection: &Connection, record_type: &str) -> anyhow::Result<Option<RecordSchema>> {
    let scope = ReadScope {
        record_type: record_type.to_owned(),
        ..ReadScope::default()
    };
    Ok(match resolve(connection, &scope)? {
        Resolved::Found(runs) => runs.last().map(|newest| newest.stored.schema.clone()),
        Resolved::NotProduced => None,
    })
}

/// A page of records.
pub struct RowsQuery<'a> {
    pub scope: &'a ReadScope,
    /// Matches the title and every text-like column.
    pub keyword: Option<&'a str>,
    /// Per-column checked values of the newest schema's columns.
    pub filters: &'a [ColumnFilter],
    pub bcp_scope: Option<&'a BcpRecordScope>,
    pub group: Option<&'a str>,
    /// A column id or `title`; emission order when absent.
    pub sort: Option<&'a str>,
    pub descending: bool,
    /// 1 to [`MAX_PAGE_LIMIT`]; anything else is refused.
    pub limit: i64,
    /// Where the previous page ended ([`RowsPage::next_cursor`]); its runs
    /// replace the scope's.
    pub cursor: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsPage {
    pub record_type: String,
    pub label: String,
    /// Records matching the query across `runs`.
    pub total: u64,
    pub runs: Vec<ReadRun>,
    pub columns: Vec<RecordColumn>,
    pub properties: Option<PropertyLayout>,
    pub messages: Option<MessageLayout>,
    pub group: Option<String>,
    pub deleted: Option<String>,
    pub media: Option<lovelycarve_plugin::schema::MediaLayout>,
    pub traits: crate::core::analysis::results::record_query::Traits,
    pub items: Vec<StoredRecord>,
    /// Continues after the last item; `None` on the last page.
    pub next_cursor: Option<String>,
}

/// Where a page ended: the runs it read, the query it answered, and the
/// last row's sort value and record id.
#[derive(Debug, Deserialize, Serialize)]
struct Cursor {
    v: u8,
    runs: Vec<String>,
    query: String,
    key: serde_json::Value,
    id: i64,
}

/// What orders a page.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Order {
    Emission,
    Title,
    /// A field of the newest schema.
    Field(usize),
}

/// One run of a union read, its fields mapped onto the newest schema.
struct Branch<'a> {
    found: &'a ScopeRun,
    /// Newest field index → this schema's field index.
    mapping: Vec<Option<usize>>,
}

/// One page of records ([`RowsQuery`]); a record type `@<trait>` reads
/// every type implementing the trait, by role.
pub fn rows(connection: &Connection, query: &RowsQuery<'_>) -> anyhow::Result<Resolved<RowsPage>> {
    anyhow::ensure!(
        (1..=MAX_PAGE_LIMIT).contains(&query.limit),
        Failure::invalid_input(format!("每页 1 到 {MAX_PAGE_LIMIT} 条：{}", query.limit))
    );
    if let Some(name) = query.scope.record_type.strip_prefix('@') {
        return traits::rows(connection, name, query);
    }
    let digest = query_digest(query)?;
    let after = query.cursor.map(decode_cursor).transpose()?;
    let pinned;
    let scope = match &after {
        Some(cursor) => {
            anyhow::ensure!(
                cursor.query == digest,
                Failure::invalid_input(
                    "游标属于另一个查询：记录类型、关键词、筛选和排序要与取得游标时相同"
                )
            );
            pinned = ReadScope {
                runs: cursor.runs.clone(),
                ..query.scope.clone()
            };
            &pinned
        }
        None => query.scope,
    };
    let found = match resolve(connection, scope)? {
        Resolved::Found(found) => found,
        Resolved::NotProduced => return Ok(Resolved::NotProduced),
    };
    let Some(newest) = found.last() else {
        return Ok(Resolved::NotProduced);
    };
    let schema = &newest.stored.schema;
    let order = match query.sort {
        None => Order::Emission,
        Some("title") => Order::Title,
        Some(field) => Order::Field(schema.field_index(field).ok_or_else(|| {
            Failure::invalid_input(format!("{} 没有列 {field}", schema.record_type))
        })?),
    };
    for filter in query.filters {
        anyhow::ensure!(
            schema.field_index(&filter.column).is_some(),
            Failure::invalid_input(format!("{} 没有列 {}", schema.record_type, filter.column))
        );
    }
    let branches: Vec<Branch<'_>> = found
        .iter()
        .map(|found| Branch {
            found,
            mapping: schema
                .fields
                .iter()
                .map(|field| {
                    let own = &found.stored.schema;
                    own.field_index(&field.id)
                        .filter(|&index| own.fields[index].kind == field.kind)
                })
                .collect(),
        })
        .collect();

    let mut total = 0;
    for branch in &branches {
        let mut parameters = Vec::new();
        if let Some(source) = branch_source(branch, schema, query, &mut parameters)? {
            let parameter_refs: Vec<&dyn ToSql> = parameters.iter().map(AsRef::as_ref).collect();
            let count: i64 = connection.query_row(
                &format!("SELECT COUNT(*) {source}"),
                parameter_refs.as_slice(),
                |row| row.get(0),
            )?;
            total += u64::try_from(count).unwrap_or_default();
        }
    }

    let direction = if query.descending { "DESC" } else { "ASC" };
    let mut parameters: Vec<Box<dyn ToSql>> = Vec::new();
    let mut selects = Vec::new();
    for branch in &branches {
        let Some(source) = branch_source(branch, schema, query, &mut parameters)? else {
            continue;
        };
        let fields = branch
            .mapping
            .iter()
            .enumerate()
            .map(|(index, mapped)| match mapped {
                Some(own) => format!(
                    ", {} AS f{index}",
                    select_value(&branch.found.stored.schema, *own)
                ),
                None => format!(", NULL AS f{index}"),
            })
            .collect::<String>();
        let key = sort_expression(branch, order);
        let keyset = match &after {
            Some(cursor) => keyset(&key, cursor, query.descending, &mut parameters)?,
            None => String::new(),
        };
        selects.push(format!(
            "SELECT r.record_id AS rid, r.title AS title, r.severity AS severity, \
             r.sources AS sources, r.run_id AS run{fields}, {key} AS sk {source}{keyset}"
        ));
    }
    let mut items = Vec::new();
    let mut last_key = SqlValue::Null;
    let mut more = false;
    if !selects.is_empty() {
        let statement_text = format!(
            "SELECT * FROM ({}) ORDER BY sk {direction}, rid {direction} LIMIT {}",
            selects.join(" UNION ALL "),
            query.limit + 1
        );
        let parameter_refs: Vec<&dyn ToSql> = parameters.iter().map(AsRef::as_ref).collect();
        let mut statement = connection.prepare(&statement_text)?;
        let key_column = 5 + schema.fields.len();
        let mut rows = statement.query(parameter_refs.as_slice())?;
        while let Some(row) = rows.next()? {
            if items.len() as i64 == query.limit {
                more = true;
                break;
            }
            last_key = row.get(key_column)?;
            items.push(stored_record(row, schema)?);
        }
    }
    let next_cursor = match items.last() {
        Some(last) if more => Some(encode_cursor(&Cursor {
            v: CURSOR_VERSION,
            runs: found.iter().map(|found| found.run.run_id.clone()).collect(),
            query: digest,
            key: key_json(&last_key),
            id: last.record_id.parse()?,
        })?),
        Some(_) | None => None,
    };
    Ok(Resolved::Found(RowsPage {
        record_type: schema.record_type.clone(),
        label: schema.label.clone(),
        total,
        runs: found
            .iter()
            .map(|found| ReadRun::of(&found.run, found.stored.record_count))
            .collect(),
        columns: record_query::columns(schema),
        properties: schema.properties.clone(),
        messages: schema.messages.clone(),
        group: schema.group.clone(),
        deleted: schema.deleted.clone(),
        media: schema.media.clone(),
        traits: record_query::traits_of(schema),
        items,
        next_cursor,
    }))
}

/// One branch's `FROM … WHERE …`, binding its parameters after those in
/// `parameters`; `None` when the branch cannot match: a filter on a column
/// its schema lacks that does not accept empty cells.
fn branch_source(
    branch: &Branch<'_>,
    newest: &RecordSchema,
    query: &RowsQuery<'_>,
    parameters: &mut Vec<Box<dyn ToSql>>,
) -> anyhow::Result<Option<String>> {
    let own = &branch.found.stored.schema;
    let mut filters = Vec::new();
    for filter in query.filters {
        let mapped = newest
            .field_index(&filter.column)
            .and_then(|index| branch.mapping[index]);
        match mapped {
            Some(index) => filters.push(ColumnFilter {
                column: own.fields[index].id.clone(),
                values: filter.values.clone(),
            }),
            // The column reads as empty here.
            None if filter.values.iter().any(String::is_empty) => {}
            None => return Ok(None),
        }
    }
    let first = parameters.len() + 1;
    parameters.push(Box::new(branch.found.run.run_id.clone()));
    parameters.push(Box::new(branch.found.stored.type_id));
    let filter = record_filter(
        own,
        &Scope {
            keyword: query.keyword,
            bcp_scope: query.bcp_scope,
            group: query.group,
            filters: &filters,
            except: None,
        },
        parameters,
    )?;
    Ok(Some(format!(
        "FROM record r JOIN {} t ON t.record_id = r.record_id \
         WHERE r.run_id = ?{first} AND r.type_id = ?{}{filter}",
        table_name(branch.found.stored.type_id),
        first + 1
    )))
}

/// The SQL that orders one branch's rows.
fn sort_expression(branch: &Branch<'_>, order: Order) -> String {
    match order {
        Order::Emission => "r.record_id".to_owned(),
        Order::Title => "r.title".to_owned(),
        Order::Field(index) => branch.mapping[index]
            .and_then(|own| sort_column(&branch.found.stored.schema, own))
            .map_or_else(|| "NULL".to_owned(), |column| format!("t.{column}")),
    }
}

/// The rows after the cursor in the page's order (SQLite orders `NULL`
/// first ascending, last descending).
fn keyset(
    key: &str,
    cursor: &Cursor,
    descending: bool,
    parameters: &mut Vec<Box<dyn ToSql>>,
) -> anyhow::Result<String> {
    let id = parameters.len() + 1;
    parameters.push(Box::new(cursor.id));
    let last = key_value(&cursor.key)?;
    if last == SqlValue::Null {
        return Ok(if descending {
            format!(" AND ({key} IS NULL AND r.record_id < ?{id})")
        } else {
            format!(" AND (({key} IS NULL AND r.record_id > ?{id}) OR {key} IS NOT NULL)")
        });
    }
    let value = parameters.len() + 1;
    parameters.push(Box::new(last));
    Ok(if descending {
        format!(
            " AND ({key} < ?{value} OR {key} IS NULL OR ({key} = ?{value} AND r.record_id < ?{id}))"
        )
    } else {
        format!(" AND ({key} > ?{value} OR ({key} = ?{value} AND r.record_id > ?{id}))")
    })
}

/// A union row as a record of the newest schema.
fn stored_record(row: &rusqlite::Row<'_>, schema: &RecordSchema) -> anyhow::Result<StoredRecord> {
    let mut values = serde_json::Map::new();
    for (index, field) in schema.fields.iter().enumerate() {
        values.insert(field.id.clone(), column_json(field.kind, row, 5 + index)?);
    }
    let sources: String = row.get(3)?;
    Ok(StoredRecord {
        record_id: row.get::<_, i64>(0)?.to_string(),
        run_id: row.get(4)?,
        record_type: schema.record_type.clone(),
        title: row.get(1)?,
        severity: row.get(2)?,
        values,
        sources: serde_json::from_str(&sources)?,
    })
}

/// What a cursor pins its query by: the record type and everything that
/// selects or orders its rows.
fn query_digest(query: &RowsQuery<'_>) -> anyhow::Result<String> {
    let text = serde_json::to_string(&serde_json::json!([
        query.scope.record_type,
        query.keyword,
        query.filters,
        query.bcp_scope,
        query.group,
        query.sort,
        query.descending,
    ]))?;
    Ok(hex::encode(&Sha256::digest(text.as_bytes())[..8]))
}

fn encode_cursor(cursor: &Cursor) -> anyhow::Result<String> {
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor)?))
}

fn decode_cursor(text: &str) -> anyhow::Result<Cursor> {
    let invalid = || Failure::invalid_input(format!("无效的游标：{text}"));
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim())
        .map_err(|_| invalid())?;
    let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    anyhow::ensure!(
        cursor.v == CURSOR_VERSION && !cursor.runs.is_empty(),
        invalid()
    );
    Ok(cursor)
}

fn key_json(value: &SqlValue) -> serde_json::Value {
    match value {
        SqlValue::Null | SqlValue::Blob(_) => serde_json::Value::Null,
        SqlValue::Integer(number) => serde_json::Value::from(*number),
        SqlValue::Real(number) => serde_json::Number::from_f64(*number)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        SqlValue::Text(text) => serde_json::Value::String(text.clone()),
    }
}

fn key_value(value: &serde_json::Value) -> anyhow::Result<SqlValue> {
    Ok(match value {
        serde_json::Value::Null => SqlValue::Null,
        serde_json::Value::Number(number) if number.is_i64() => {
            SqlValue::Integer(number.as_i64().unwrap_or_default())
        }
        serde_json::Value::Number(number) => SqlValue::Real(number.as_f64().unwrap_or_default()),
        serde_json::Value::String(text) => SqlValue::Text(text.clone()),
        serde_json::Value::Bool(_) | serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            anyhow::bail!(Failure::invalid_input("无效的游标"))
        }
    })
}

mod traits;

#[cfg(test)]
mod tests;
