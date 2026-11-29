//! What the result tree shows under a record type of a published run: how
//! many records its deletion flag marks (`RecordSchema::deleted`) and the
//! sub-items of its group field (`RecordSchema::group`), each with its
//! record and deletion counts.

use lovelycarve_plugin::schema::{FieldKind, RecordSchema};
use rusqlite::Connection;

use super::{
    models::{ResultGroup, ResultGroups},
    record_query::{columns, RunRecordType},
    record_store::{column_json, table_name, value_column},
};

/// Most sub-items listed under one record type.
pub const MAX_TREE_GROUPS: usize = 200;

/// Records of one run's record type whose deletion flag is set; `None` when
/// the type declares no flag.
pub fn deleted_count(
    connection: &Connection,
    run_id: &str,
    record_type: &RunRecordType,
) -> anyhow::Result<Option<u64>> {
    let Some(flag) = deleted_column(&record_type.schema) else {
        return Ok(None);
    };
    let deleted: i64 = connection.query_row(
        &format!(
            "SELECT COUNT(*) FROM record r JOIN {} t ON t.record_id = r.record_id
             WHERE r.run_id = ?1 AND r.type_id = ?2 AND {flag} = 1",
            table_name(record_type.type_id)
        ),
        rusqlite::params![run_id, record_type.type_id],
        |row| row.get(0),
    )?;
    Ok(Some(count(deleted)))
}

/// The values of one run's record type's group field, most records first;
/// `None` when the type declares no group field. Text without content
/// (missing or empty) is one sub-item, the one a `""` group selects.
pub fn groups(
    connection: &Connection,
    run_id: &str,
    record_type: &RunRecordType,
) -> anyhow::Result<Option<ResultGroups>> {
    let schema = &record_type.schema;
    let Some(index) = schema
        .group
        .as_deref()
        .and_then(|field| schema.field_index(field))
    else {
        return Ok(None);
    };
    let kind = schema.fields[index].kind;
    let column = format!("t.{}", value_column(index));
    let key = match kind {
        FieldKind::Text
        | FieldKind::Enum
        | FieldKind::Path
        | FieldKind::Ip
        | FieldKind::Hash
        | FieldKind::Url => format!("NULLIF({column}, '')"),
        FieldKind::Bool
        | FieldKind::Int
        | FieldKind::Float
        | FieldKind::Timestamp
        | FieldKind::Size
        | FieldKind::Duration
        | FieldKind::List
        | FieldKind::Json
        | FieldKind::Ref
        | FieldKind::File
        | FieldKind::Blob
        | FieldKind::Geo => column,
    };
    let deleted =
        deleted_column(schema).map_or_else(|| "0".to_owned(), |flag| format!("SUM({flag} = 1)"));
    let mut statement = connection.prepare(&format!(
        "SELECT {key} AS grouped, COUNT(*), COALESCE({deleted}, 0)
         FROM record r JOIN {} t ON t.record_id = r.record_id
         WHERE r.run_id = ?1 AND r.type_id = ?2
         GROUP BY grouped
         ORDER BY COUNT(*) DESC, grouped ASC
         LIMIT {}",
        table_name(record_type.type_id),
        MAX_TREE_GROUPS + 1
    ))?;
    let mut values = statement
        .query_map(rusqlite::params![run_id, record_type.type_id], |row| {
            let value = column_json(kind, row, 0)?;
            Ok(ResultGroup {
                filter: filter_text(&value),
                value,
                count: count(row.get(1)?),
                deleted: count(row.get(2)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let truncated = values.len() > MAX_TREE_GROUPS;
    values.truncate(MAX_TREE_GROUPS);
    let column = columns(schema).into_iter().nth(index).ok_or_else(|| {
        anyhow::anyhow!("group field {index} of {} is missing", schema.record_type)
    })?;
    Ok(Some(ResultGroups {
        column,
        values,
        truncated,
    }))
}

/// The value column of the schema's deletion flag.
fn deleted_column(schema: &RecordSchema) -> Option<String> {
    let index = schema.field_index(schema.deleted.as_deref()?)?;
    (schema.fields[index].kind == FieldKind::Bool).then(|| format!("t.{}", value_column(index)))
}

/// A group value as the column filter of a records query reads it.
fn filter_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::Array(_)
        | serde_json::Value::Object(_) => value.to_string(),
    }
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or_default()
}

#[cfg(test)]
mod tests;
