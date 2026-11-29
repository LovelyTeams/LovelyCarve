use std::path::Path;

use lovelycarve_plugin::{
    protocol::WireRecord, record::SourceRef, FieldKind, FieldSchema, RecordSchema, Value as Packed,
};
use serde_json::{json, Value};

use super::*;
use crate::{
    cli::Output,
    core::{
        analysis::results::record_store::{
            begin_run, publish, NewRun, RecordWriter, RunCompletion, RunTarget,
        },
        casework::{case_ledger, case_ledger_evidence, case_lock::CaseLock},
        evidence::image::ReadFaultReport,
    },
};

/// The evidence the fixture registers; its path names the alias `img-1`.
const IMAGE: &str = "img-1";

fn users() -> RecordSchema {
    RecordSchema::new("test.user", "用户")
        .title("{name}")
        .field(FieldSchema::new("name", "用户名", FieldKind::Text).key())
        .field(FieldSchema::new("uid", "UID", FieldKind::Int))
}

/// A case with one evidence item and a published run of three users on
/// `linux@part:1`.
fn case() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("case");
    let ledger = case_ledger::test_support::ledger(directory.path());
    case_ledger_evidence::test_support::add(&ledger, IMAGE);
    drop(ledger);
    begin_run(
        directory.path(),
        IMAGE,
        &NewRun {
            run_id: "run_users",
            job_key: "org.test/users#linux@part:1",
            plugin_id: "org.test",
            plugin_version: "1.0.0",
            analyzer: "users",
            analyzer_name: "用户",
            category: "baseinfo",
            target: &RunTarget {
                kind: "system".to_owned(),
                id: "linux@part:1".to_owned(),
                label: "Linux · part:1".to_owned(),
            },
            options: &json!({}),
            profile: &json!({}),
            inputs: &[],
            schema_hash: "fnv1a64:0",
            library_sha256: None,
            started_at: "2026-11-29T00:00:00Z",
        },
    )
    .expect("begin");
    let mut writer =
        RecordWriter::open(directory.path(), IMAGE, "run_users", &[users()]).expect("writer");
    let user = |name: &str, uid: i64| WireRecord {
        record_type: "test.user".to_owned(),
        values: vec![Packed::from(name), Packed::from(uid)],
        title: None,
        severity: None,
        sources: vec![SourceRef::path("part:1", "etc/passwd")],
    };
    writer
        .insert_batch(&[user("root", 0), user("kali", 1000), user("guest", 1001)])
        .expect("records");
    drop(writer);
    publish(
        directory.path(),
        IMAGE,
        "run_users",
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
    directory
}

fn command(words: &[&str]) -> Command {
    let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
    crate::cli::runtime::parse(&words)
        .expect("arguments")
        .command
        .expect("a command")
}

fn read_json(case: &Path, words: &[&str]) -> Value {
    match read_only(case, &command(words)).expect("read") {
        Output::Json(json) => json.value().clone(),
        _ => panic!("results answer with JSON"),
    }
}

#[test]
fn results_are_read_while_another_process_holds_the_case() {
    let case = case();
    // What the desktop app or a case backend holds while the case is open.
    let _held = CaseLock::acquire(case.path()).expect("case lock");

    let listed = read_json(case.path(), &["results", "ls"]);
    assert_eq!(
        (
            listed["items"][0]["evidence"].clone(),
            listed["items"][0]["recordType"].clone(),
            listed["items"][0]["count"].clone(),
            listed["items"][0]["runId"].clone(),
        ),
        (
            json!(IMAGE),
            json!("test.user"),
            json!(3),
            json!("run_users")
        )
    );

    let first = read_json(
        case.path(),
        &[
            "results",
            "rows",
            "test.user",
            "--sort",
            "uid",
            "--desc",
            "--limit",
            "2",
        ],
    );
    let names = |page: &Value| -> Vec<Value> {
        page["items"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|item| item["values"]["name"].clone())
            .collect()
    };
    assert_eq!(names(&first), vec![json!("guest"), json!("kali")]);
    assert_eq!(first["total"], 3);
    assert_eq!(
        first["items"][0]["sources"][0]["address"],
        json!("/img-1/part:1/etc/passwd")
    );
    let cursor = first["nextCursor"].as_str().expect("next page").to_owned();
    let second = read_json(
        case.path(),
        &[
            "results",
            "rows",
            "test.user",
            "--sort",
            "uid",
            "--desc",
            "--limit",
            "2",
            "--cursor",
            &cursor,
        ],
    );
    assert_eq!(
        (names(&second), second["nextCursor"].clone()),
        (vec![json!("root")], Value::Null)
    );
    let all = read_json(
        case.path(),
        &["results", "rows", "test.user", "--all", "--limit", "1"],
    );
    assert_eq!(names(&all).len(), 3);

    let schema = read_json(case.path(), &["results", "schema", "test.user"]);
    assert_eq!(
        (schema["source"].clone(), schema["fields"][1]["id"].clone()),
        (json!("published"), json!("uid"))
    );
}

#[test]
fn exports_write_a_new_file_only_and_unknown_types_name_their_producers() {
    let case = case();
    let output = case.path().join("users.csv");
    let output_text = output.to_string_lossy().into_owned();
    let exported = read_json(
        case.path(),
        &[
            "results",
            "export",
            "test.user",
            "-o",
            &output_text,
            "--format",
            "csv",
        ],
    );
    assert_eq!(exported["count"], 3);
    let text = std::fs::read_to_string(&output).expect("export");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "recordId,runId,title,name,uid,sources");
    assert!(
        lines[1].ends_with(",root,0,/img-1/part:1/etc/passwd"),
        "{}",
        lines[1]
    );
    assert_eq!(lines.len(), 4);
    let again = read_only(
        case.path(),
        &command(&["results", "export", "test.user", "-o", &output_text]),
    )
    .expect_err("never overwrites");
    assert_eq!(again.code, "alreadyExists");

    let missing = read_only(case.path(), &command(&["results", "rows", "test.group"]))
        .expect_err("not produced");
    assert_eq!(
        (
            missing.code.as_str(),
            missing
                .details
                .as_ref()
                .map(|details| details["recordType"].clone())
        ),
        ("notFound", Some(json!("test.group")))
    );
    let replaced = read_only(
        case.path(),
        &command(&["results", "rows", "test.user", "--run", "run_gone"]),
    )
    .expect_err("unknown run");
    assert_eq!(replaced.code, "notFound");
}
