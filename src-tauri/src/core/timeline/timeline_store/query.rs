//! query implementation.
use super::*;

// ── Timeline queries for types, buckets, details, and range ──

/// Build shared filters and return the WHERE expression and bind arguments. Return `"1=1"` for an
/// empty filter set.
pub(super) fn build_filters(query: &TimelineQuery) -> (String, Vec<Value>) {
    let mut conditions: Vec<String> = Vec::new();
    let mut values: Vec<Value> = Vec::new();
    if let Some(start) = query.start {
        values.push(Value::Integer(start));
        conditions.push(format!("tl_time >= ?{}", values.len()));
    }
    if let Some(end) = query.end {
        values.push(Value::Integer(end));
        conditions.push(format!("tl_time <= ?{}", values.len()));
    }
    if !query.from_apps.is_empty() && query.pairs.is_empty() {
        let slots: Vec<String> = query
            .from_apps
            .iter()
            .map(|app| {
                values.push(Value::Text(app.clone()));
                format!("?{}", values.len())
            })
            .collect();
        conditions.push(format!("from_app IN ({})", slots.join(",")));
    }
    if !query.data_types.is_empty() && query.pairs.is_empty() {
        let slots: Vec<String> = query
            .data_types
            .iter()
            .map(|data_type| {
                values.push(Value::Integer(*data_type as i64));
                format!("?{}", values.len())
            })
            .collect();
        conditions.push(format!("type IN ({})", slots.join(",")));
    }
    if !query.pairs.is_empty() {
        // Use row-valued IN to match the selected (from_app, type) pairs exactly.
        let slots: Vec<String> = query
            .pairs
            .iter()
            .map(|pair| {
                values.push(Value::Text(pair.from_app.clone()));
                let app_slot = values.len();
                values.push(Value::Integer(pair.data_type as i64));
                format!("(?{app_slot}, ?{})", values.len())
            })
            .collect();
        conditions.push(format!("(from_app, type) IN (VALUES {})", slots.join(",")));
    }
    if let Some(text) = query
        .text
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        values.push(Value::Text(format!("%{}%", like_needle(text))));
        conditions.push(format!("content LIKE ?{} ESCAPE '\\'", values.len()));
    }
    if !query.show_delete {
        conditions.push("\"delete\" = 0".to_string());
    }
    if conditions.is_empty() {
        ("1=1".to_string(), values)
    } else {
        (conditions.join(" AND "), values)
    }
}

/// Escape LIKE values the same way as global_search_store.
pub(super) fn like_needle(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub(super) fn value_params(values: &[Value]) -> Vec<&dyn ToSql> {
    values.iter().map(|value| value as &dyn ToSql).collect()
}

/// Count events by from_app and type to build the two-level application and data type list.
pub fn types(conn: &Connection) -> anyhow::Result<Vec<TimelineTypeGroup>> {
    let (where_clause, values) = build_filters(&TimelineQuery {
        show_delete: true,
        ..Default::default()
    });
    let sql = format!(
        "SELECT from_app, type, COUNT(*) FROM timeline WHERE {where_clause}
         GROUP BY from_app, type ORDER BY from_app, type"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(value_params(&values).as_slice(), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut groups: Vec<TimelineTypeGroup> = Vec::new();
    for row in rows {
        let (from_app, data_type, count) = row?;
        let info = TimelineTypeInfo {
            data_type: data_type as i32,
            data_type_name: data_type_name(data_type as i32),
            count: count as u64,
        };
        match groups.last_mut() {
            // Keep group order by from_app and merge adjacent entries for the same application.
            Some(group) if group.from_app == from_app => group.types.push(info),
            _ => groups.push(TimelineTypeGroup {
                from_app,
                types: vec![info],
            }),
        }
    }
    Ok(groups)
}

/// Use strftime to aggregate with the supplied time-zone offset. Page long bucket sets using
/// `limit/offset`.
pub fn count_buckets(
    conn: &Connection,
    query: &TimelineQuery,
    limit: Option<u64>,
    offset: u64,
) -> anyhow::Result<Vec<TimelineBucket>> {
    let (where_clause, mut values) = build_filters(query);
    let format_slot = values.len() + 1;
    let tz_slot = values.len() + 2;
    values.push(Value::Text(query.time_unit.strftime_format().to_string()));
    values.push(Value::Text(format!("{:+} hours", query.time_zone_hours)));
    let limit_clause = match limit {
        Some(limit) => {
            values.push(Value::Integer(limit as i64));
            format!("LIMIT ?{}", values.len())
        }
        None => "LIMIT -1".to_string(),
    };
    values.push(Value::Integer(offset as i64));
    let offset_slot = values.len();
    let sql = format!(
        "SELECT strftime(?{format_slot}, tl_time, 'unixepoch', ?{tz_slot}) AS bucket,
                COUNT(*) AS cnt
         FROM timeline WHERE {where_clause}
         GROUP BY bucket ORDER BY bucket {limit_clause} OFFSET ?{offset_slot}"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(value_params(&values).as_slice(), |row| {
        Ok(TimelineBucket {
            date_str: row.get(0)?,
            count: row.get::<_, i64>(1)? as u64,
        })
    })?;
    Ok(rows.flatten().collect())
}

pub(super) fn map_row(row: &rusqlite::Row<'_>, eid: &str) -> rusqlite::Result<TimelineRow> {
    Ok(TimelineRow {
        id: row.get(0)?,
        oid: row.get(1)?,
        tid: row.get(2)?,
        eid: eid.to_string(),
        deleted: row.get::<_, i64>(3)? != 0,
        tl_time: row.get(4)?,
        from_app: row.get(5)?,
        data_type: row.get::<_, i64>(6)? as i32,
        tl_flag: row.get(7)?,
        content: row.get(8)?,
        extra: row.get(9)?,
    })
}

/// Read a detail page and issue a matching COUNT for `total`, as in flat file queries, without a
/// window count. Set each row's evidence ID from the database's `eid`.
pub fn page(
    conn: &Connection,
    eid: &str,
    page_query: &TimelinePageQuery,
) -> anyhow::Result<TimelineDataPage> {
    let (where_clause, mut values) = build_filters(&page_query.query);
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM timeline WHERE {where_clause}"),
        value_params(&values).as_slice(),
        |row| row.get(0),
    )?;
    values.push(Value::Integer(page_query.limit as i64));
    let limit_slot = values.len();
    values.push(Value::Integer(page_query.skip as i64));
    let offset_slot = values.len();
    let order = if page_query.ascending { "ASC" } else { "DESC" };
    let sql = format!(
        "SELECT {ROW_COLUMNS} FROM timeline WHERE {where_clause}
         ORDER BY tl_time {order}, id {order}
         LIMIT ?{limit_slot} OFFSET ?{offset_slot}"
    );
    let mut statement = conn.prepare(&sql)?;
    let items = statement
        .query_map(value_params(&values).as_slice(), |row| map_row(row, eid))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TimelineDataPage {
        items,
        total: total as u64,
    })
}

/// Time range from `min/max(tl_time)`, or `None` for an empty table.
pub fn time_range(conn: &Connection) -> anyhow::Result<Option<(i64, i64)>> {
    let (where_clause, values) = build_filters(&TimelineQuery {
        show_delete: true,
        ..Default::default()
    });
    conn.query_row(
        &format!("SELECT MIN(tl_time), MAX(tl_time) FROM timeline WHERE {where_clause}"),
        value_params(&values).as_slice(),
        |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
    )
    .optional()
    // The aggregate always yields one result row. NULL bounds mean that there are no timestamps.
    .map(|range| range.and_then(|(min, max)| min.zip(max)))
    .map_err(Into::into)
}

/// Stream export rows in `tl_time asc` order using the same filters as the detail table, without
/// holding all rows in memory.
pub fn export_rows(
    conn: &Connection,
    eid: &str,
    query: &TimelineQuery,
    mut on_row: impl FnMut(&TimelineRow) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let (where_clause, values) = build_filters(query);
    let sql = format!(
        "SELECT {ROW_COLUMNS} FROM timeline WHERE {where_clause} ORDER BY tl_time ASC, id ASC"
    );
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query(value_params(&values).as_slice())?;
    let mut yielded = 0u64;
    while let Some(row) = rows.next()? {
        on_row(&map_row(row, eid)?)?;
        yielded += 1;
    }
    Ok(yielded)
}
