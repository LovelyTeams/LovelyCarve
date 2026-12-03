//! The segments answer as the SQL projection did.
//!
//! The same generated events go into an in-memory SQLite table of the
//! projection's former schema, in the order the segments read them (base,
//! then each run), and into segments. Random queries then run as the former
//! SQL (kept here as the reference) and through [`TimelineView`]; the
//! answers must be equal, row ids aside. This pins the filters, the `LIKE`
//! comparison, the `strftime` bucket keys with their time zone offsets, the
//! orders and the paging.

use rusqlite::types::Value;
use rusqlite::ToSql;

use super::tests::publish_rows;
use super::*;

const EID: &str = "img-1";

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

const APPS: [(&str, i32); 5] = [
    ("part:0", DATA_TYPE_FILE),
    ("part:2", DATA_TYPE_FILE),
    ("org.demo", DATA_TYPE_PLUGIN_EVENT),
    ("NTFS USN · part:2", DATA_TYPE_NTFS_USN),
    ("org.other", DATA_TYPE_PLUGIN_EVENT),
];
const CONTENT: [&str; 8] = [
    "/Windows/System32/config/SAM",
    "/Users/Alice/Desktop/a_b%c.txt",
    "访问 https://example.test/系统",
    "Ärger und Äpfel",
    "/data/Ä/ä/back\\slash",
    "name · MFT #42 · 父目录 MFT #5",
    "",
    "/windows/system32/drivers/etc/hosts",
];

fn times(random: &mut Lcg) -> i64 {
    match random.below(10) {
        // A handful of distinct times: ties across segments.
        0..=4 => 1_600_000_000 + random.below(6) as i64 * 86_399,
        5 | 6 => random.below(4_000_000_000) as i64 - 1_000_000_000,
        // The edges of SQLite's date range, and past them.
        7 => *random.pick(&[
            -210_866_760_000,
            -210_866_759_999,
            -62_167_219_200,
            253_402_300_799,
            253_402_300_800,
            -210_866_760_001,
        ]),
        _ => 1_700_000_000 + random.below(3) as i64 * 3_600,
    }
}

fn row(random: &mut Lcg, index: usize, tid: &str) -> TimelineInsertRow {
    let (app, data_type) = *random.pick(&APPS);
    TimelineInsertRow {
        oid: format!("ntfs:{app}:{index}"),
        tid: tid.to_string(),
        deleted: random.below(4) == 0,
        tl_time: times(random),
        from_app: app.to_string(),
        data_type,
        tl_flag: random.pick(&["修改", "login", "删除 / 关闭"]).to_string(),
        content: format!(
            "{}{}",
            random.pick(&CONTENT),
            random.pick(&["", "/x", "SYSTEM32"])
        ),
        extra: if random.below(3) == 0 {
            format!("{{\"n\":{index}}}")
        } else {
            String::new()
        },
    }
}

/// The former SQL projection table with `rows` in id order.
fn reference_table(rows: &[TimelineInsertRow]) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().expect("memory db");
    conn.execute_batch(
        r#"CREATE TABLE timeline (
            id INTEGER PRIMARY KEY,
            oid TEXT NOT NULL,
            tid TEXT NOT NULL DEFAULT '',
            "delete" INTEGER NOT NULL DEFAULT 0,
            tl_time INTEGER NOT NULL,
            from_app TEXT NOT NULL DEFAULT '',
            type INTEGER NOT NULL,
            tl_flag TEXT NOT NULL DEFAULT '',
            content TEXT NOT NULL DEFAULT '',
            extra TEXT NOT NULL DEFAULT ''
        );"#,
    )
    .expect("schema");
    for row in rows {
        conn.execute(
            r#"INSERT INTO timeline (oid, tid, "delete", tl_time, from_app, type, tl_flag, content, extra)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
            rusqlite::params![
                row.oid,
                row.tid,
                row.deleted,
                row.tl_time,
                row.from_app,
                row.data_type,
                row.tl_flag,
                row.content,
                row.extra
            ],
        )
        .expect("insert");
    }
    conn
}

// ── The former SQL queries ──

fn build_filters(query: &TimelineQuery) -> (String, Vec<Value>) {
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
                values.push(Value::Integer(i64::from(*data_type)));
                format!("?{}", values.len())
            })
            .collect();
        conditions.push(format!("type IN ({})", slots.join(",")));
    }
    if !query.pairs.is_empty() {
        let slots: Vec<String> = query
            .pairs
            .iter()
            .map(|pair| {
                values.push(Value::Text(pair.from_app.clone()));
                let app_slot = values.len();
                values.push(Value::Integer(i64::from(pair.data_type)));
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
        let needle = text
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        values.push(Value::Text(format!("%{needle}%")));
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

fn params(values: &[Value]) -> Vec<&dyn ToSql> {
    values.iter().map(|value| value as &dyn ToSql).collect()
}

fn sql_buckets(
    conn: &rusqlite::Connection,
    query: &TimelineQuery,
    limit: Option<u64>,
    offset: u64,
) -> Vec<TimelineBucket> {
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
    // The former query let the NULL bucket of times outside SQLite's range take a slot of
    // LIMIT/OFFSET and then dropped it; such times are now left out before paging.
    let sql = format!(
        "SELECT strftime(?{format_slot}, tl_time, 'unixepoch', ?{tz_slot}) AS bucket, COUNT(*)
         FROM timeline WHERE {where_clause}
         GROUP BY bucket HAVING bucket IS NOT NULL ORDER BY bucket {limit_clause} OFFSET ?{offset_slot}"
    );
    let mut statement = conn.prepare(&sql).expect("buckets sql");
    statement
        .query_map(params(&values).as_slice(), |row| {
            Ok(TimelineBucket {
                date_str: row.get(0)?,
                count: row.get::<_, i64>(1)? as u64,
            })
        })
        .expect("buckets")
        .collect::<Result<_, _>>()
        .expect("bucket rows")
}

/// A row without its id: (oid, tid, deleted, time, app, type, flag, content, extra).
type Plain = (
    String,
    String,
    bool,
    i64,
    String,
    i32,
    String,
    String,
    String,
);

fn plain(row: &TimelineRow) -> Plain {
    (
        row.oid.clone(),
        row.tid.clone(),
        row.deleted,
        row.tl_time,
        row.from_app.clone(),
        row.data_type,
        row.tl_flag.clone(),
        row.content.clone(),
        row.extra.clone(),
    )
}

fn sql_page(conn: &rusqlite::Connection, page_query: &TimelinePageQuery) -> (u64, Vec<Plain>) {
    let (where_clause, mut values) = build_filters(&page_query.query);
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM timeline WHERE {where_clause}"),
            params(&values).as_slice(),
            |row| row.get(0),
        )
        .expect("total");
    values.push(Value::Integer(page_query.limit as i64));
    let limit_slot = values.len();
    values.push(Value::Integer(page_query.skip as i64));
    let offset_slot = values.len();
    let order = if page_query.ascending { "ASC" } else { "DESC" };
    let sql = format!(
        r#"SELECT oid, tid, "delete", tl_time, from_app, type, tl_flag, content, extra
           FROM timeline WHERE {where_clause}
           ORDER BY tl_time {order}, id {order} LIMIT ?{limit_slot} OFFSET ?{offset_slot}"#
    );
    let mut statement = conn.prepare(&sql).expect("page sql");
    let rows = statement
        .query_map(params(&values).as_slice(), |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get::<_, i64>(2)? != 0,
                row.get(3)?,
                row.get(4)?,
                row.get::<_, i64>(5)? as i32,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ))
        })
        .expect("page")
        .collect::<Result<Vec<Plain>, _>>()
        .expect("rows");
    (total as u64, rows)
}

fn sql_types(conn: &rusqlite::Connection) -> Vec<(String, i32, u64)> {
    let mut statement = conn
        .prepare("SELECT from_app, type, COUNT(*) FROM timeline GROUP BY from_app, type ORDER BY from_app, type")
        .expect("types sql");
    statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get::<_, i64>(1)? as i32,
                row.get::<_, i64>(2)? as u64,
            ))
        })
        .expect("types")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn sql_range(conn: &rusqlite::Connection) -> Option<(i64, i64)> {
    conn.query_row(
        "SELECT MIN(tl_time), MAX(tl_time) FROM timeline",
        [],
        |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
    )
    .map(|(min, max)| min.zip(max))
    .expect("range")
}

fn random_query(random: &mut Lcg) -> TimelineQuery {
    let mut query = TimelineQuery {
        time_zone_hours: *random.pick(&[-12, -5, 0, 1, 8, 14]),
        time_unit: *random.pick(&[
            TimelineUnit::Year,
            TimelineUnit::Month,
            TimelineUnit::Day,
            TimelineUnit::Hour,
            TimelineUnit::Minute,
            TimelineUnit::Second,
        ]),
        show_delete: random.below(2) == 0,
        ..Default::default()
    };
    if random.below(3) == 0 {
        query.start = Some(times(random));
    }
    if random.below(3) == 0 {
        query.end = Some(times(random));
    }
    if random.below(4) == 0 {
        query.from_apps = vec![
            random.pick(&APPS).0.to_string(),
            random.pick(&APPS).0.to_string(),
        ];
    }
    if random.below(4) == 0 {
        query.data_types = vec![random.pick(&APPS).1];
    }
    if random.below(4) == 0 {
        let (from_app, data_type) = *random.pick(&APPS);
        query.pairs = vec![TimelineTypePair {
            from_app: from_app.to_string(),
            data_type,
        }];
    }
    if random.below(2) == 0 {
        query.text = Some(
            random
                .pick(&[
                    "system32", "SYS", "ä", "Ä", "/da", "a/b", "  ", "%", "_", "\\", "a_b%c",
                    "  Alice ", "系统",
                ])
                .to_string(),
        );
    }
    query
}

#[test]
fn segments_answer_every_query_as_the_sql_projection_did() {
    let mut random = Lcg(42);
    let base: Vec<TimelineInsertRow> = (0..700).map(|index| row(&mut random, index, "")).collect();
    let first: Vec<TimelineInsertRow> = (700..850)
        .map(|index| row(&mut random, index, "run-1"))
        .collect();
    let second: Vec<TimelineInsertRow> = (850..900)
        .map(|index| row(&mut random, index, "run-2"))
        .collect();
    // Within each segment the rows read in (time, arrival) order; the table
    // gets them in the segments' reading order, which its ids then keep.
    let mut ordered = Vec::new();
    for rows in [&base, &first, &second] {
        let mut sorted: Vec<(usize, &TimelineInsertRow)> = rows.iter().enumerate().collect();
        sorted.sort_by_key(|(arrival, row)| (row.tl_time, *arrival));
        ordered.extend(sorted.into_iter().map(|(_, row)| row.clone()));
    }
    let conn = reference_table(&ordered);
    let published = publish_rows(&base, &[("run-1", first), ("run-2", second)]);
    let view = &published.view;

    let types: Vec<(String, i32, u64)> = view
        .types()
        .expect("types")
        .into_iter()
        .flat_map(|group| {
            group
                .types
                .into_iter()
                .map(move |info| (group.from_app.clone(), info.data_type, info.count))
        })
        .collect();
    assert_eq!(types, sql_types(&conn));
    assert_eq!(view.time_range().expect("range"), sql_range(&conn));

    for case in 0..300 {
        let query = random_query(&mut random);
        let (limit, offset) = match random.below(3) {
            0 => (None, 0),
            1 => (Some(random.below(5) + 1), random.below(4)),
            _ => (Some(1000), 0),
        };
        let buckets = view.count_buckets(&query, limit, offset).expect("buckets");
        if buckets != sql_buckets(&conn, &query, limit, offset) {
            panic!(
                "case {case}: buckets of {query:?} at {limit:?}+{offset}:\n segments {:?}\n sql      {:?}",
                view.count_buckets(&query, None, 0).expect("buckets"),
                sql_buckets(&conn, &query, None, 0),
            );
        }
        let page_query = TimelinePageQuery {
            query: query.clone(),
            skip: random.below(120),
            limit: *random.pick(&[1, 7, 50, 2000]),
            ascending: random.below(2) == 0,
        };
        let page = view.page(EID, &page_query).expect("page");
        let (total, rows) = sql_page(&conn, &page_query);
        assert_eq!(page.total, total, "case {case}: total of {query:?}");
        let items: Vec<Plain> = page.items.iter().map(plain).collect();
        assert_eq!(items, rows, "case {case}: page of {page_query:?}");

        let mut exported = Vec::new();
        view.export_rows(EID, &query, |row| {
            exported.push(plain(row));
            Ok(())
        })
        .expect("export");
        let (_, everything) = sql_page(
            &conn,
            &TimelinePageQuery {
                query: query.clone(),
                skip: 0,
                limit: u64::MAX,
                ascending: true,
            },
        );
        assert_eq!(exported, everything, "case {case}: export of {query:?}");
    }
}
