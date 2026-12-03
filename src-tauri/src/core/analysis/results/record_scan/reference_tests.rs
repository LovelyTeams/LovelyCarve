//! Scans split over several connections answer as the single statements did that the queries used
//! before (kept here as the reference): random pages, value counts and group counts over a run whose
//! records lie between those of another run.

use std::path::Path;

use lovelycarve_plugin::{
    protocol::WireRecord, FieldKind, FieldSchema, RecordSchema, Value as WireValue,
};

use super::*;
use crate::core::{
    analysis::results::{
        record_groups,
        record_query::{
            self, record_filter, ColumnFilter, ColumnValuesQuery, RecordsQuery, RunRecordType,
            Scope,
        },
        record_store::{
            begin_run, column_json, publish, sort_column, value_column, NewRun, RecordWriter,
            RunCompletion, RunTarget,
        },
    },
    evidence::image::ReadFaultReport,
};

struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound.max(1)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

const TEXTS: [&str; 11] = [
    "alpha",
    "Beta",
    "beta",
    "100%",
    "under_score",
    "back\\slash",
    "中文名",
    "Ärger",
    "",
    "x/y z",
    "ALPHA 2",
];
const TIMES: [&str; 4] = [
    "2026-01-02T03:04:05+08:00",
    "2026-01-02T03:04:05",
    "1999-12-31T23:59:59Z",
    "2026-05-05T00:00:00.123Z",
];

fn schema() -> RecordSchema {
    RecordSchema::new("test.row", "行")
        .title("{name} / {uid}")
        .field(FieldSchema::new("name", "名称", FieldKind::Text).key())
        .field(FieldSchema::new("uid", "UID", FieldKind::Int))
        .field(FieldSchema::new("ratio", "比例", FieldKind::Float))
        .field(FieldSchema::new("size", "大小", FieldKind::Size))
        .field(FieldSchema::new("seen", "时间", FieldKind::Timestamp))
        .field(FieldSchema::new("flag", "已删除", FieldKind::Bool).hidden())
        .field(FieldSchema::new("folder", "文件夹", FieldKind::Text))
        .field(FieldSchema::new("tags", "标签", FieldKind::List))
        .group("folder")
        .deleted("flag")
}

fn row(random: &mut Lcg) -> WireRecord {
    let mut value = |make: &mut dyn FnMut(&mut Lcg) -> WireValue| match random.below(6) {
        0 => WireValue::Nil,
        _ => make(random),
    };
    let values = vec![
        value(&mut |random| WireValue::from(*random.pick(&TEXTS))),
        value(&mut |random| WireValue::from(random.below(9) as i64 - 4)),
        value(&mut |random| {
            // Whole numbers among them: they sort and group with their integers elsewhere.
            WireValue::from(*random.pick(&[0.5, -2.5, 3.0, 3.25, 1e20]))
        }),
        value(&mut |random| {
            WireValue::from(*random.pick(&[0u64, 5, 4096, 1 << 40, u64::MAX, u64::MAX - 1]))
        }),
        value(&mut |random| WireValue::from(*random.pick(&TIMES))),
        value(&mut |random| WireValue::Boolean(random.below(2) == 1)),
        value(&mut |random| WireValue::from(*random.pick(&["收件箱", "草稿箱", ""]))),
        value(&mut |random| {
            WireValue::Array(vec![
                WireValue::from(*random.pick(&TEXTS)),
                WireValue::from("x"),
            ])
        }),
    ];
    WireRecord {
        record_type: "test.row".to_owned(),
        values,
        title: None,
        severity: None,
        sources: Vec::new(),
    }
}

fn begin(case: &Path, run_id: &str) {
    begin_run(
        case,
        "image",
        &NewRun {
            run_id,
            job_key: &format!("org.test/{run_id}"),
            plugin_id: "org.test",
            plugin_version: "1.0.0",
            analyzer: "rows",
            analyzer_name: "行",
            category: "communication",
            target: &RunTarget::default(),
            options: &serde_json::json!({}),
            profile: &serde_json::json!({}),
            inputs: &[],
            schema_hash: "fnv1a64:0",
            library_sha256: None,
            started_at: "2026-11-28T00:00:00Z",
        },
    )
    .expect("begin run");
}

fn finish(case: &Path, run_id: &str) {
    publish(
        case,
        "image",
        run_id,
        &RunCompletion {
            summary: None,
            finished_at: "2026-11-28T00:00:01Z",
            read_faults: &ReadFaultReport::default(),
            inputs: None,
            upstream: &[],
        },
    )
    .expect("publish")
    .expect("published");
}

/// What the former queries selected: `FROM … WHERE …` with its parameters.
fn source(stored: &RunRecordType, scope: &Scope<'_>) -> (String, Vec<Value>) {
    let mut parameters = vec![
        Value::Text("run-a".to_owned()),
        Value::Integer(stored.type_id),
    ];
    let filter = record_filter(&stored.schema, scope, &mut parameters).expect("filter");
    (
        format!(
            "FROM record r JOIN {} t ON t.record_id = r.record_id
             WHERE r.run_id = ?1 AND r.type_id = ?2{filter}",
            table_name(stored.type_id)
        ),
        parameters,
    )
}

fn sql_page(
    connection: &Connection,
    stored: &RunRecordType,
    query: &RecordsQuery<'_>,
) -> (u64, Vec<i64>) {
    let (source, parameters) = source(
        stored,
        &Scope {
            keyword: query.keyword,
            bcp_scope: None,
            group: query.group,
            filters: query.filters,
            except: None,
        },
    );
    let order = match query.sort {
        Some("title") => "r.title".to_owned(),
        Some(field) => stored
            .schema
            .field_index(field)
            .and_then(|index| sort_column(&stored.schema, index))
            .map_or_else(|| "r.record_id".to_owned(), |column| format!("t.{column}")),
        None => "r.record_id".to_owned(),
    };
    let direction = if query.descending { "DESC" } else { "ASC" };
    let bind = || rusqlite::params_from_iter(parameters.iter());
    let total: i64 = connection
        .query_row(&format!("SELECT COUNT(*) {source}"), bind(), |row| {
            row.get(0)
        })
        .expect("total");
    let mut statement = connection
        .prepare(&format!(
            "SELECT r.record_id {source}
             ORDER BY {order} {direction}, r.record_id {direction}
             LIMIT {} OFFSET {}",
            query.limit, query.skip
        ))
        .expect("page");
    let ids = statement
        .query_map(bind(), |row| row.get(0))
        .expect("rows")
        .collect::<Result<Vec<i64>, _>>()
        .expect("ids");
    (total as u64, ids)
}

/// The value counts of a column as the former statements gave them: total, truncated, (JSON value,
/// count) in order.
fn sql_values(
    connection: &Connection,
    stored: &RunRecordType,
    query: &ColumnValuesQuery<'_>,
) -> (u64, bool, Vec<(serde_json::Value, u64)>) {
    let index = stored.schema.field_index(query.column).expect("field");
    let kind = stored.schema.fields[index].kind;
    let column = value_column(index);
    let (source, parameters) = source(
        stored,
        &Scope {
            keyword: query.keyword,
            bcp_scope: None,
            group: query.group,
            filters: query.filters,
            except: Some(query.column),
        },
    );
    let bind = || rusqlite::params_from_iter(parameters.iter());
    let total: i64 = connection
        .query_row(&format!("SELECT COUNT(*) {source}"), bind(), |row| {
            row.get(0)
        })
        .expect("total");
    let mut statement = connection
        .prepare(&format!(
            "SELECT t.{column}, COUNT(*) {source}
             GROUP BY t.{column}
             ORDER BY COUNT(*) DESC, t.{column} ASC
             LIMIT {}",
            query.limit + 1
        ))
        .expect("values");
    let mut values = statement
        .query_map(bind(), |row| {
            Ok((column_json(kind, row, 0)?, row.get::<_, i64>(1)? as u64))
        })
        .expect("rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("values");
    let truncated = values.len() > query.limit as usize;
    values.truncate(query.limit as usize);
    (total as u64, truncated, values)
}

#[test]
fn split_scans_answer_as_single_statements() {
    let directory = tempfile::tempdir().expect("case");
    let case = directory.path();
    let mut random = Lcg(11);
    for run in ["run-a", "run-b"] {
        begin(case, run);
    }
    let schemas = [schema()];
    let mut first = RecordWriter::open(case, "image", "run-a", &schemas).expect("writer");
    let mut second = RecordWriter::open(case, "image", "run-b", &schemas).expect("writer");
    for _ in 0..40 {
        // Records of the other run lie between, in changing numbers.
        let mine: Vec<WireRecord> = (0..10).map(|_| row(&mut random)).collect();
        first.insert_batch(&mine).expect("insert");
        let others: Vec<WireRecord> = (0..random.below(25)).map(|_| row(&mut random)).collect();
        second.insert_batch(&others).expect("insert");
    }
    drop((first, second));
    finish(case, "run-a");
    finish(case, "run-b");
    let connection = record_query::open(case, "image")
        .expect("open")
        .expect("database");
    let types = record_query::run_record_types(&connection, "run-a").expect("types");
    let stored = &types[0];
    assert_eq!(stored.record_count, 400);

    let fields = [
        "name", "uid", "ratio", "size", "seen", "flag", "folder", "title", "missing",
    ];
    let keywords = ["a", "beta", "%", "_s", "\\", "中", "x/y", "zzz", "  "];
    let filter_values = [
        "",
        "alpha",
        "Beta",
        "100%",
        "5",
        "0",
        "3",
        "3.25",
        "-2.5",
        "true",
        "0",
        "收件箱",
        "2026-01-02T03:04:05",
    ];
    for case_number in 0..600 {
        let filters: Vec<ColumnFilter> = (0..random.below(3))
            .map(|_| ColumnFilter {
                column: random.pick(&fields[..7]).to_string(),
                values: (0..1 + random.below(3))
                    .map(|_| random.pick(&filter_values).to_string())
                    .collect(),
            })
            .collect();
        let keyword = (random.below(3) == 0).then(|| *random.pick(&keywords));
        let sort = (random.below(5) != 0).then(|| *random.pick(&fields));
        let query = RecordsQuery {
            run_id: "run-a",
            record_type: "test.row",
            keyword,
            filters: &filters,
            bcp_scope: None,
            group: (random.below(4) == 0).then(|| *random.pick(&["收件箱", "", "无"])),
            sort,
            descending: random.below(2) == 0,
            skip: random.below(420) as i64,
            limit: *random.pick(&[1, 7, 50, 500]),
        };
        let page = record_query::records_page(&connection, &query).expect("page");
        let ids: Vec<i64> = page
            .items
            .iter()
            .map(|record| record.record_id.parse().expect("id"))
            .collect();
        assert_eq!(
            (page.total, ids),
            sql_page(&connection, stored, &query),
            "page {case_number}: {keyword:?} {filters:?} {sort:?} {} {} {} {:?}",
            query.descending,
            query.skip,
            query.limit,
            query.group
        );

        let values = ColumnValuesQuery {
            run_id: "run-a",
            record_type: "test.row",
            keyword,
            bcp_scope: None,
            group: query.group,
            column: random.pick(&fields[..7]),
            filters: &filters,
            limit: *random.pick(&[1, 3, 200]),
        };
        let counted = record_query::column_values(&connection, &values).expect("values");
        assert_eq!(
            (
                counted.total,
                counted.truncated,
                counted
                    .values
                    .iter()
                    .map(|value| (value.value.clone(), value.count))
                    .collect::<Vec<_>>()
            ),
            sql_values(&connection, stored, &values),
            "values {case_number}: {} {keyword:?} {filters:?}",
            values.column
        );
    }

    // The sub-items of the result tree and the deletion flags.
    let expected: Vec<(serde_json::Value, u64, u64)> = {
        let mut statement = connection
            .prepare(&format!(
                "SELECT NULLIF(t.c6, '') AS grouped, COUNT(*), COALESCE(SUM(t.c5 = 1), 0)
                 FROM record r JOIN {} t ON t.record_id = r.record_id
                 WHERE r.run_id = 'run-a' AND r.type_id = ?1
                 GROUP BY grouped ORDER BY COUNT(*) DESC, grouped ASC",
                table_name(stored.type_id)
            ))
            .expect("groups");
        let rows = statement
            .query_map([stored.type_id], |row| {
                Ok((
                    column_json(FieldKind::Text, row, 0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                ))
            })
            .expect("rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("groups");
        rows
    };
    let groups = record_groups::groups(&connection, "run-a", stored)
        .expect("groups")
        .expect("a group field");
    assert_eq!(
        groups
            .values
            .iter()
            .map(|group| (group.value.clone(), group.count, group.deleted))
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        record_groups::deleted_count(&connection, "run-a", stored).expect("deleted"),
        Some(expected.iter().map(|(_, _, deleted)| deleted).sum::<u64>())
    );
}

/// The values SQLite orders, and their order and equality in Rust.
#[test]
fn values_compare_and_hash_as_sqlite_orders_them() {
    let connection = Connection::open_in_memory().expect("database");
    let values = [
        Value::Null,
        Value::Integer(i64::MIN),
        Value::Integer(-1),
        Value::Integer(0),
        Value::Integer(9_007_199_254_740_993),
        Value::Integer(i64::MAX),
        Value::Real(-0.0),
        Value::Real(-1.5),
        Value::Real(1.5),
        Value::Real(9_007_199_254_740_992.0),
        Value::Real(9.3e18),
        Value::Text(String::new()),
        Value::Text("Z".to_owned()),
        Value::Text("a".to_owned()),
        Value::Text("中".to_owned()),
        Value::Blob(vec![0xFF]),
    ];
    for left in &values {
        for right in &values {
            let compared: Option<i64> = connection
                .query_row(
                    "SELECT (SELECT CASE WHEN a < b THEN -1 WHEN a > b THEN 1 ELSE 0 END FROM (SELECT ?1 AS a, ?2 AS b)
                             WHERE a IS NOT NULL AND b IS NOT NULL)",
                    [left, right],
                    |row| row.get(0),
                )
                .expect("compare");
            let order = value_order(left, right);
            match (left, right) {
                // `<` is not defined on NULL: it sorts before everything else.
                (Value::Null, Value::Null) => assert_eq!(order, Ordering::Equal),
                (Value::Null, _) => assert_eq!(order, Ordering::Less, "{left:?} {right:?}"),
                (_, Value::Null) => assert_eq!(order, Ordering::Greater, "{left:?} {right:?}"),
                _ => assert_eq!(
                    Some(match order {
                        Ordering::Less => -1,
                        Ordering::Equal => 0,
                        Ordering::Greater => 1,
                    }),
                    compared,
                    "{left:?} {right:?}"
                ),
            }
            // Equal values are one group, so they must hash alike.
            if order == Ordering::Equal {
                let hash = |value: &Value| {
                    let mut state = std::collections::hash_map::DefaultHasher::new();
                    GroupValue(value.clone()).hash(&mut state);
                    state.finish()
                };
                assert_eq!(hash(left), hash(right), "{left:?} {right:?}");
            }
        }
    }
}
