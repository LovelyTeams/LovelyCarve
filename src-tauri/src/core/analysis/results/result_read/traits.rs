//! Reading by trait (`@account`): every published record type implementing
//! the trait, its fields named by role, read one type after another by
//! [`super::rows`]. A cursor names the type it is in (`<index>|<cursor>`);
//! filters, sorting and the columns are roles.

use std::collections::BTreeMap;

use lovelycarve_plugin::schema::{traits, RecordSchema};
use rusqlite::Connection;

use super::{published_types, ReadRun, ReadScope, Resolved, RowsPage, RowsQuery};
use crate::core::{
    analysis::results::{
        models::RecordColumn,
        record_query::{ColumnFilter, StoredRecord, Traits},
    },
    common::error::Failure,
};

/// One record type implementing the trait, and its runs in scope.
struct TraitType {
    schema: RecordSchema,
    /// Role → field id.
    roles: BTreeMap<String, String>,
    runs: Vec<String>,
}

fn parse_cursor(cursor: Option<&str>) -> anyhow::Result<(usize, Option<String>)> {
    let Some(cursor) = cursor else {
        return Ok((0, None));
    };
    let invalid = || Failure::invalid_input("游标不属于这个特征查询");
    let (index, inner) = cursor.split_once('|').ok_or_else(invalid)?;
    let index = index.parse().map_err(|_| invalid())?;
    Ok((
        index,
        Some(inner.to_owned()).filter(|inner| !inner.is_empty()),
    ))
}

/// One page of the records implementing trait `name` (see the module docs).
pub(super) fn rows(
    connection: &Connection,
    name: &str,
    query: &RowsQuery<'_>,
) -> anyhow::Result<Resolved<RowsPage>> {
    let definition = traits::definition(name).ok_or_else(|| {
        Failure::invalid_input(format!(
            "没有特征 {name}；可用：{}",
            traits::TRAITS
                .iter()
                .map(|definition| definition.name)
                .collect::<Vec<_>>()
                .join("、")
        ))
    })?;
    let scope = query.scope;
    let mut types: Vec<TraitType> = Vec::new();
    for found in published_types(connection)? {
        let run = &found.run;
        let in_scope = if scope.runs.is_empty() {
            scope
                .target
                .as_deref()
                .is_none_or(|target| run.target.id == target)
                && scope
                    .analyzer
                    .as_deref()
                    .is_none_or(|analyzer| super::names_analyzer(run, analyzer))
        } else {
            scope.runs.contains(&run.run_id)
        };
        if !in_scope {
            continue;
        }
        let Some(roles) = traits::roles(&found.stored.schema, name) else {
            continue;
        };
        let record_type = &found.stored.schema.record_type;
        match types
            .iter_mut()
            .find(|known| known.schema.record_type == *record_type)
        {
            Some(known) => known.runs.push(run.run_id.clone()),
            None => types.push(TraitType {
                schema: found.stored.schema.clone(),
                roles,
                runs: vec![run.run_id.clone()],
            }),
        }
    }
    if types.is_empty() {
        return Ok(Resolved::NotProduced);
    }
    types.sort_by(|left, right| left.schema.record_type.cmp(&right.schema.record_type));
    let (mut index, mut inner) = parse_cursor(query.cursor)?;
    let field = |known: &TraitType, role: &str| known.roles.get(role).cloned();

    // Totals and runs over every type.
    let mut total = 0;
    let mut runs: Vec<ReadRun> = Vec::new();
    let mut pages = Vec::with_capacity(types.len());
    for known in &types {
        let filters: Option<Vec<ColumnFilter>> = query
            .filters
            .iter()
            .map(|filter| {
                field(known, &filter.column).map(|column| ColumnFilter {
                    column,
                    values: filter.values.clone(),
                })
            })
            .collect();
        pages.push(filters);
    }
    let mut items: Vec<StoredRecord> = Vec::new();
    let mut next_cursor = None;
    for (position, known) in types.iter().enumerate() {
        // A filter on a role the type does not map matches none of it.
        let Some(filters) = &pages[position] else {
            if position == index {
                index += 1;
                inner = None;
            }
            continue;
        };
        let sort = query.sort.and_then(|role| field(known, role));
        let reading = position == index && next_cursor.is_none();
        let scope = ReadScope {
            record_type: known.schema.record_type.clone(),
            runs: known.runs.clone(),
            ..ReadScope::default()
        };
        let page = super::rows(
            connection,
            &RowsQuery {
                scope: &scope,
                keyword: query.keyword,
                filters,
                bcp_scope: None,
                group: None,
                sort: sort.as_deref(),
                descending: query.descending,
                limit: if reading { query.limit } else { 1 },
                cursor: if reading { inner.as_deref() } else { None },
            },
        )?;
        let Resolved::Found(page) = page else {
            continue;
        };
        total += page.total;
        for run in &page.runs {
            if !runs.iter().any(|known| known.run_id == run.run_id) {
                runs.push(run.clone());
            }
        }
        if !reading {
            continue;
        }
        items.extend(page.items.into_iter().map(|mut item| {
            item.values = definition
                .roles
                .iter()
                .filter_map(|role| {
                    let own = known.roles.get(role.name)?;
                    Some((role.name.to_owned(), item.values.remove(own)?))
                })
                .collect();
            item
        }));
        next_cursor = match page.next_cursor {
            Some(next) => Some(format!("{position}|{next}")),
            None if position + 1 < types.len() => Some(format!("{}|", position + 1)),
            None => None,
        };
    }
    let columns = definition
        .roles
        .iter()
        .map(|role| {
            let kind = types
                .iter()
                .find_map(|known| {
                    let own = known.roles.get(role.name)?;
                    known
                        .schema
                        .fields
                        .iter()
                        .find(|field| &field.id == own)
                        .map(|field| field.kind.as_str())
                })
                .unwrap_or("text");
            RecordColumn {
                id: role.name.to_owned(),
                label: role.name.to_owned(),
                kind,
                key: role.required,
                hidden: false,
                timeline: None,
                choices: Vec::new(),
                references: None,
            }
        })
        .collect();
    Ok(Resolved::Found(RowsPage {
        record_type: format!("@{name}"),
        label: name.to_owned(),
        total,
        runs,
        columns,
        properties: None,
        messages: None,
        group: None,
        deleted: None,
        media: None,
        traits: Traits::new(),
        items,
        next_cursor,
    }))
}
