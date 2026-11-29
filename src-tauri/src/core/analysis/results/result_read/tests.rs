use std::path::Path;

use lovelycarve_plugin::{
    protocol::WireRecord, record::SourceRef, FieldKind, FieldSchema, RecordSchema, Value,
};

use super::*;
use crate::core::{
    analysis::results::record_store::{
        begin_run, publish, NewRun, RecordWriter, RunCompletion, RunTarget,
    },
    common::error::{code_of, ErrorCode},
    evidence::image::ReadFaultReport,
};

const IMAGE: &str = "image";

fn user_schema(with_shell: bool) -> RecordSchema {
    let schema = RecordSchema::new("test.user", "用户")
        .title("{name}")
        .field(FieldSchema::new("name", "用户名", FieldKind::Text).key())
        .field(FieldSchema::new("uid", "UID", FieldKind::Int));
    if with_shell {
        schema.field(FieldSchema::new("shell", "Shell", FieldKind::Text))
    } else {
        schema
    }
}

fn user(name: &str, uid: Option<i64>, shell: Option<&str>) -> WireRecord {
    let mut values = vec![Value::from(name), uid.map_or(Value::Nil, Value::from)];
    if let Some(shell) = shell {
        values.push(Value::from(shell));
    }
    WireRecord {
        record_type: "test.user".to_owned(),
        values,
        title: None,
        severity: None,
        sources: vec![SourceRef::path("part:1", "etc/passwd")],
    }
}

/// Publishes one run of the `users` job on `target` with `records`.
fn run(case: &Path, run_id: &str, target: &str, schema: RecordSchema, records: &[WireRecord]) {
    begin_run(
        case,
        IMAGE,
        &NewRun {
            run_id,
            job_key: &format!("org.test/users#{target}"),
            plugin_id: "org.test",
            plugin_version: "1.0.0",
            analyzer: "users",
            analyzer_name: "用户",
            category: "baseinfo",
            target: &RunTarget {
                kind: "system".to_owned(),
                id: target.to_owned(),
                label: format!("Linux · {target}"),
            },
            options: &serde_json::json!({}),
            profile: &serde_json::json!({}),
            inputs: &[],
            schema_hash: "fnv1a64:0",
            library_sha256: None,
            started_at: "2026-11-29T00:00:00Z",
        },
    )
    .expect("begin");
    let mut writer = RecordWriter::open(case, IMAGE, run_id, &[schema]).expect("writer");
    if !records.is_empty() {
        writer.insert_batch(records).expect("records");
    }
    drop(writer);
    publish(
        case,
        IMAGE,
        run_id,
        &RunCompletion {
            summary: None,
            finished_at: "2026-11-29T00:00:01Z",
            read_faults: &ReadFaultReport::default(),
            inputs: None,
            upstream: &[],
        },
    )
    .expect("publish")
    .expect("published");
}

fn scope(target: Option<&str>) -> ReadScope {
    ReadScope {
        record_type: "test.user".to_owned(),
        target: target.map(str::to_owned),
        ..ReadScope::default()
    }
}

fn query<'a>(scope: &'a ReadScope, limit: i64, cursor: Option<&'a str>) -> RowsQuery<'a> {
    RowsQuery {
        scope,
        keyword: None,
        filters: &[],
        bcp_scope: None,
        group: None,
        sort: None,
        descending: false,
        limit,
        cursor,
    }
}

fn page(connection: &Connection, query: &RowsQuery<'_>) -> RowsPage {
    match rows(connection, query).expect("rows") {
        Resolved::Found(page) => page,
        Resolved::NotProduced => panic!("the type was produced"),
    }
}

fn names(page: &RowsPage) -> Vec<String> {
    page.items
        .iter()
        .map(|item| item.values["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Two targets: an older run without the `shell` column and a newer one
/// with it, plus a third target whose run found nobody.
fn fixture() -> (tempfile::TempDir, Connection) {
    let case = tempfile::tempdir().expect("case");
    run(
        case.path(),
        "run_a",
        "linux@part:1",
        user_schema(false),
        &[user("root", Some(0), None), user("daemon", None, None)],
    );
    run(
        case.path(),
        "run_b",
        "linux@part:2",
        user_schema(true),
        &[
            user("kali", Some(1000), Some("/bin/zsh")),
            user("guest", Some(1001), Some("")),
        ],
    );
    run(case.path(), "run_c", "linux@part:3", user_schema(true), &[]);
    let connection = record_query::open(case.path(), IMAGE)
        .expect("open")
        .expect("records.db");
    (case, connection)
}

#[test]
fn a_type_of_several_runs_reads_as_one_table_page_by_page() {
    let (_case, connection) = fixture();
    let everything = scope(None);
    let first = page(&connection, &query(&everything, 3, None));
    assert_eq!(
        (first.total, names(&first), first.runs.len()),
        (
            4,
            vec!["root".to_owned(), "daemon".to_owned(), "kali".to_owned()],
            3
        )
    );
    assert_eq!(
        first
            .columns
            .iter()
            .map(|column| column.id.as_str())
            .collect::<Vec<_>>(),
        vec!["name", "uid", "shell"],
        "the newest run's columns"
    );
    assert_eq!(first.items[0].values["shell"], serde_json::Value::Null);
    assert_eq!(first.items[0].run_id, "run_a");
    let cursor = first.next_cursor.clone().expect("more");
    let second = page(&connection, &query(&everything, 3, Some(&cursor)));
    assert_eq!(
        (names(&second), second.next_cursor),
        (vec!["guest".to_owned()], None)
    );

    // A type a run declared without records reads as nothing with its run.
    let empty = page(&connection, &query(&scope(Some("linux@part:3")), 10, None));
    assert_eq!(
        (
            empty.total,
            empty.items.len(),
            empty.runs[0].run_id.as_str()
        ),
        (0, 0, "run_c")
    );
    assert_eq!(
        rows(
            &connection,
            &RowsQuery {
                scope: &ReadScope {
                    record_type: "test.group".to_owned(),
                    ..ReadScope::default()
                },
                ..query(&everything, 10, None)
            }
        )
        .expect("rows"),
        Resolved::NotProduced
    );
}

#[test]
fn sorted_pages_continue_across_runs_and_empty_cells() {
    let (_case, connection) = fixture();
    let everything = scope(None);
    for descending in [false, true] {
        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let current = page(
                &connection,
                &RowsQuery {
                    sort: Some("uid"),
                    descending,
                    ..query(&everything, 1, cursor.as_deref())
                },
            );
            seen.extend(names(&current));
            match current.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let mut expected = vec!["daemon", "root", "kali", "guest"];
        if descending {
            expected.reverse();
        }
        assert_eq!(seen, expected, "descending: {descending}");
    }
}

#[test]
fn filters_on_a_column_an_older_schema_lacks_match_only_empty_cells() {
    let (_case, connection) = fixture();
    let everything = scope(None);
    let filter = |values: &[&str]| ColumnFilter {
        column: "shell".to_owned(),
        values: values.iter().map(|value| value.to_string()).collect(),
    };
    let zsh = [filter(&["/bin/zsh"])];
    let empty = [filter(&[""])];
    let by = |filters: &[ColumnFilter]| {
        names(&page(
            &connection,
            &RowsQuery {
                filters,
                ..query(&everything, 10, None)
            },
        ))
    };
    assert_eq!(by(&zsh), vec!["kali"]);
    assert_eq!(by(&empty), vec!["root", "daemon", "guest"]);
    let keyword = page(
        &connection,
        &RowsQuery {
            keyword: Some("ROO"),
            ..query(&everything, 10, None)
        },
    );
    assert_eq!(names(&keyword), vec!["root"]);
}

#[test]
fn pinned_runs_fail_once_replaced_and_limits_are_never_clamped() {
    let (case, connection) = fixture();
    let everything = scope(None);
    let first = page(&connection, &query(&everything, 1, None));
    let cursor = first.next_cursor.expect("more");
    // The job of the first target runs again.
    run(
        case.path(),
        "run_a2",
        "linux@part:1",
        user_schema(true),
        &[user("root", Some(0), Some("/bin/bash"))],
    );
    let error = rows(&connection, &query(&everything, 1, Some(&cursor))).expect_err("replaced");
    assert_eq!(code_of(&error), Some(ErrorCode::SourceChanged));
    assert!(error.to_string().contains("run_a2"), "{error}");
    let pinned = ReadScope {
        runs: vec!["run_a".to_owned()],
        ..scope(None)
    };
    let error = rows(&connection, &query(&pinned, 1, None)).expect_err("replaced");
    assert_eq!(code_of(&error), Some(ErrorCode::SourceChanged));

    for limit in [0, MAX_PAGE_LIMIT + 1] {
        let error = rows(&connection, &query(&everything, limit, None)).expect_err("limit");
        assert_eq!(code_of(&error), Some(ErrorCode::InvalidInput), "{limit}");
    }
    let other = RowsQuery {
        keyword: Some("root"),
        ..query(&everything, 1, Some(&cursor))
    };
    let error = rows(&connection, &other).expect_err("another query");
    assert_eq!(code_of(&error), Some(ErrorCode::InvalidInput));
    let unknown = RowsQuery {
        sort: Some("missing"),
        ..query(&everything, 1, None)
    };
    assert_eq!(
        code_of(&rows(&connection, &unknown).expect_err("column")),
        Some(ErrorCode::InvalidInput)
    );
}

#[test]
fn trait_reads_cover_every_type_implementing_the_trait() {
    let case = tempfile::tempdir().expect("case");
    let chat = RecordSchema::new("chat.account", "账户")
        .field(FieldSchema::new("wxid", "账号", FieldKind::Text).key())
        .field(FieldSchema::new("nickname", "昵称", FieldKind::Text))
        .implements("account", [("id", "wxid"), ("name", "nickname")]);
    let mail = RecordSchema::new("mail.account", "邮箱")
        .field(FieldSchema::new("address", "地址", FieldKind::Text).key())
        .implements("account", [("id", "address")]);
    let record = |record_type: &str, values: Vec<Value>| WireRecord {
        record_type: record_type.to_owned(),
        values,
        title: None,
        severity: None,
        sources: Vec::new(),
    };
    run(
        case.path(),
        "run_chat",
        "linux@part:1",
        chat,
        &[record(
            "chat.account",
            vec![Value::from("wxid_a"), Value::from("甲")],
        )],
    );
    run(
        case.path(),
        "run_mail",
        "linux@part:2",
        mail,
        &[
            record("mail.account", vec![Value::from("a@example.com")]),
            record("mail.account", vec![Value::from("b@example.com")]),
        ],
    );
    let connection = record_query::open(case.path(), IMAGE)
        .expect("open")
        .expect("records");
    let accounts = ReadScope {
        record_type: "@account".to_owned(),
        ..ReadScope::default()
    };
    let listed = |page: &RowsPage| -> Vec<(String, serde_json::Value, serde_json::Value)> {
        page.items
            .iter()
            .map(|item| {
                (
                    item.record_type.clone(),
                    item.values.get("id").cloned().unwrap_or_default(),
                    item.values.get("name").cloned().unwrap_or_default(),
                )
            })
            .collect()
    };
    let first = page(&connection, &query(&accounts, 2, None));
    assert_eq!(first.total, 3);
    assert_eq!(
        first
            .columns
            .iter()
            .map(|column| column.id.as_str())
            .collect::<Vec<_>>(),
        vec!["id", "name"]
    );
    assert_eq!(
        listed(&first),
        vec![(
            "chat.account".to_owned(),
            serde_json::json!("wxid_a"),
            serde_json::json!("甲")
        )]
    );
    let second = page(
        &connection,
        &query(&accounts, 2, first.next_cursor.as_deref()),
    );
    assert_eq!(
        listed(&second),
        vec![
            (
                "mail.account".to_owned(),
                serde_json::json!("a@example.com"),
                serde_json::Value::Null
            ),
            (
                "mail.account".to_owned(),
                serde_json::json!("b@example.com"),
                serde_json::Value::Null
            ),
        ]
    );
    assert_eq!(second.next_cursor, None);
    let unknown = ReadScope {
        record_type: "@payment".to_owned(),
        ..ReadScope::default()
    };
    assert_eq!(
        code_of(&rows(&connection, &query(&unknown, 10, None)).expect_err("unknown trait")),
        Some(ErrorCode::InvalidInput)
    );
}

#[test]
fn entries_list_every_declared_type_of_every_published_run() {
    let (_case, connection) = fixture();
    let listed: Vec<(String, u64, String)> = entries(&connection)
        .expect("entries")
        .into_iter()
        .map(|entry| (entry.run.target.id, entry.count, entry.run.run_id))
        .collect();
    assert_eq!(
        listed,
        vec![
            ("linux@part:1".to_owned(), 2, "run_a".to_owned()),
            ("linux@part:2".to_owned(), 2, "run_b".to_owned()),
            ("linux@part:3".to_owned(), 0, "run_c".to_owned()),
        ]
    );
    assert_eq!(
        schema(&connection, "test.user")
            .expect("schema")
            .map(|schema| schema.fields.len()),
        Some(3),
        "the newest schema"
    );
}
