use std::path::Path;

use lovelycarve_plugin::{
    protocol::WireRecord, FieldKind, FieldSchema, MessageLayout, RecordSchema, Value,
};

use super::*;
use crate::core::{
    analysis::results::{
        record_query::{self, ColumnValuesQuery, RecordsQuery},
        record_store::{begin_run, publish, NewRun, RecordWriter, RunCompletion, RunTarget},
    },
    evidence::image::ReadFaultReport,
};

fn sms_schema() -> RecordSchema {
    RecordSchema::new("test.sms", "短信")
        .field(FieldSchema::new("number", "号码", FieldKind::Text))
        .field(FieldSchema::new("body", "内容", FieldKind::Text))
        .field(FieldSchema::new("time", "时间", FieldKind::Timestamp))
        .field(FieldSchema::new("sent", "发出", FieldKind::Bool).hidden())
        .field(FieldSchema::new("folder", "文件夹", FieldKind::Text))
        .field(FieldSchema::new("removed", "已删除", FieldKind::Bool).hidden())
        .messages(
            MessageLayout::new("body")
                .time("time")
                .sender("number")
                .outgoing("sent"),
        )
        .group("folder")
        .deleted("removed")
}

fn sms(folder: Option<&str>, removed: bool) -> WireRecord {
    WireRecord {
        record_type: "test.sms".to_owned(),
        values: vec![
            Value::from("10086"),
            Value::from("验证码 1234"),
            Value::from("2025-08-22T17:36:28+08:00"),
            Value::Boolean(false),
            folder.map_or(Value::Nil, Value::from),
            Value::Boolean(removed),
        ],
        title: None,
        severity: None,
        sources: Vec::new(),
    }
}

fn publish_messages(case_dir: &Path, schema: RecordSchema, records: &[WireRecord]) {
    begin_run(
        case_dir,
        "image",
        &NewRun {
            run_id: "messages",
            job_key: "org.test/messages",
            plugin_id: "org.test",
            plugin_version: "1.0.0",
            analyzer: "messages",
            analyzer_name: "短信",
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
    let mut writer = RecordWriter::open(case_dir, "image", "messages", &[schema]).expect("writer");
    writer.insert_batch(records).expect("insert");
    drop(writer);
    publish(
        case_dir,
        "image",
        "messages",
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

fn page(group: Option<&str>) -> RecordsQuery<'_> {
    RecordsQuery {
        run_id: "messages",
        record_type: "test.sms",
        keyword: None,
        filters: &[],
        bcp_scope: None,
        group,
        sort: None,
        descending: false,
        skip: 0,
        limit: 100,
    }
}

#[test]
fn groups_and_deletion_flags_are_counted_and_scope_the_records() {
    let directory = tempfile::tempdir().expect("case");
    publish_messages(
        directory.path(),
        sms_schema(),
        &[
            sms(Some("收件箱"), false),
            sms(Some("收件箱"), true),
            sms(Some("收件箱"), false),
            sms(Some("草稿箱"), true),
            sms(Some(""), false),
            sms(None, false),
        ],
    );
    let connection = record_query::open(directory.path(), "image")
        .expect("open")
        .expect("database");
    let types = record_query::run_record_types(&connection, "messages").expect("types");
    let stored = &types[0];
    assert_eq!(
        deleted_count(&connection, "messages", stored).expect("deleted"),
        Some(2)
    );
    let groups = groups(&connection, "messages", stored)
        .expect("groups")
        .expect("declared");
    let folder = record_query::columns(&sms_schema())
        .into_iter()
        .find(|column| column.id == "folder");
    assert_eq!(Some(groups.column), folder);
    assert_eq!(
        groups.values,
        vec![
            ResultGroup {
                value: serde_json::json!("收件箱"),
                filter: "收件箱".to_owned(),
                count: 3,
                deleted: 1,
            },
            ResultGroup {
                value: serde_json::Value::Null,
                filter: String::new(),
                count: 2,
                deleted: 0,
            },
            ResultGroup {
                value: serde_json::json!("草稿箱"),
                filter: "草稿箱".to_owned(),
                count: 1,
                deleted: 1,
            },
        ]
    );
    assert!(!groups.truncated);

    let totals: Vec<u64> = [
        None,
        Some("收件箱"),
        Some(""),
        Some("草稿箱"),
        Some("无此项"),
    ]
    .into_iter()
    .map(|group| {
        record_query::records_page(&connection, &page(group))
            .expect("page")
            .total
    })
    .collect();
    assert_eq!(totals, [6, 3, 2, 1, 0]);
    let inbox = record_query::records_page(&connection, &page(Some("收件箱"))).expect("page");
    assert_eq!(
        (inbox.messages, inbox.group, inbox.deleted),
        (
            sms_schema().messages,
            Some("folder".to_owned()),
            Some("removed".to_owned())
        )
    );
    let numbers = record_query::column_values(
        &connection,
        &ColumnValuesQuery {
            run_id: "messages",
            record_type: "test.sms",
            keyword: None,
            bcp_scope: None,
            group: Some("收件箱"),
            column: "number",
            filters: &[],
            limit: 10,
        },
    )
    .expect("facet");
    assert_eq!(numbers.total, 3);
}

#[test]
fn record_types_without_roles_report_none() {
    let directory = tempfile::tempdir().expect("case");
    let mut plain = sms_schema();
    plain.group = None;
    plain.deleted = None;
    publish_messages(directory.path(), plain, &[sms(Some("收件箱"), true)]);
    let connection = record_query::open(directory.path(), "image")
        .expect("open")
        .expect("database");
    let types = record_query::run_record_types(&connection, "messages").expect("types");
    assert_eq!(
        (
            deleted_count(&connection, "messages", &types[0]).expect("deleted"),
            groups(&connection, "messages", &types[0]).expect("groups"),
        ),
        (None, None)
    );
    // A group selection without a declared group field keeps every record.
    let kept = record_query::records_page(&connection, &page(Some("草稿箱"))).expect("page");
    assert_eq!(kept.total, 1);
}
