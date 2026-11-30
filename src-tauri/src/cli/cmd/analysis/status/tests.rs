use std::path::PathBuf;

use lovelycarve_plugin::{
    protocol::WireRecord, record::SourceRef, FieldKind, FieldSchema, RecordSchema, Value as Packed,
};
use serde_json::{json, Value};

use super::super::{AnalyzeArgs, AnalyzeCommand};
use super::*;
use crate::{
    cli::cmd::{read_case_files, reads_case_files, Command},
    core::{
        analysis::results::record_store::{
            begin_run, publish, NewRun, RecordWriter, RunCompletion, RunTarget,
        },
        casework::{case_ledger, case_ledger_evidence, case_lock::CaseLock},
        evidence::image::ReadFaultReport,
        extensions::{
            plugin::{test_manifest, TaskTrigger},
            task_scheduler::{NewTask, SchedTaskStatus},
        },
    },
};

/// The evidence the fixture registers; its path names the alias `img-1`.
const IMAGE: &str = "img-1";
const LINUX: &str = "linux@part:1";

fn definitions() -> Vec<PluginDefinition> {
    vec![PluginDefinition::from_manifest(
        PathBuf::from("."),
        test_manifest(json!({
            "id": "org.test.linux",
            "analyzers": [
                { "id": "users", "label": "用户", "target": "os.linux", "emits": ["test.user"] },
                { "id": "usb", "label": "USB", "target": "os.linux", "emits": ["linux.usb"] },
            ],
        })),
    )]
}

fn users() -> RecordSchema {
    RecordSchema::new("test.user", "用户")
        .title("{name}")
        .field(FieldSchema::new("name", "用户名", FieldKind::Text).key())
}

/// A case with one evidence item: on `linux@part:1`, users published two
/// records and USB failed.
fn case() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("case");
    let ledger = case_ledger::test_support::ledger(directory.path());
    case_ledger_evidence::test_support::add(&ledger, IMAGE);
    drop(ledger);
    let store = TaskStore::open(&case_paths::ledger_path(directory.path())).expect("tasks");
    let evidence_id = store
        .evidence_id_for_image(IMAGE)
        .expect("evidence")
        .expect("registered");
    for (analyzer, status) in [
        ("users", SchedTaskStatus::Success),
        ("usb", SchedTaskStatus::Failed),
    ] {
        let task = store
            .insert_task(&NewTask {
                name: format!("org.test.linux/{analyzer}"),
                display_name: analyzer.to_owned(),
                type_name: "baseinfo".to_owned(),
                evidence_id,
                plugin_id: "org.test.linux".to_owned(),
                analyzer: analyzer.to_owned(),
                trigger: TaskTrigger::Manually,
                parent_tid: None,
                params: TaskParams {
                    system_id: Some(LINUX.to_owned()),
                    target_label: Some("Linux · part:1".to_owned()),
                    ..TaskParams::default()
                },
                single_instance: true,
                internal: false,
                depends_on: String::new(),
            })
            .expect("task")
            .into_record();
        let error = (status == SchedTaskStatus::Failed).then_some("读取失败");
        store
            .update_status(task.id, status, error)
            .expect("status")
            .expect("task row");
    }
    begin_run(
        directory.path(),
        IMAGE,
        &NewRun {
            run_id: "run_users",
            job_key: &format!("org.test.linux/users#{LINUX}"),
            plugin_id: "org.test.linux",
            plugin_version: "1.0.0",
            analyzer: "users",
            analyzer_name: "用户",
            category: "baseinfo",
            target: &RunTarget {
                kind: "os.linux".to_owned(),
                id: LINUX.to_owned(),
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
    let user = |name: &str| WireRecord {
        record_type: "test.user".to_owned(),
        values: vec![Packed::from(name)],
        title: None,
        severity: None,
        sources: vec![SourceRef::path("part:1", "etc/passwd")],
    };
    writer
        .insert_batch(&[user("root"), user("kali")])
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

fn source(case: &std::path::Path) -> ResultSource {
    ResultSource {
        packages: Some(definitions()),
        ..ResultSource::of_case(case).expect("source")
    }
}

fn listed(source: &ResultSource, args: &StatusArgs, detected: &Detected) -> Value {
    match list(source, args, detected).expect("status") {
        Output::Json(json) => json.value().clone(),
        _ => panic!("the status answers with JSON"),
    }
}

/// Each job as (target, analyzer, state).
fn outline(value: &Value) -> Vec<(String, String, String)> {
    value["items"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|item| {
            (
                render::cell(&item["target"]["id"]),
                render::cell(&item["analyzer"]),
                render::cell(&item["state"]),
            )
        })
        .collect()
}

fn row(target: &str, analyzer: &str, state: &str) -> (String, String, String) {
    (target.to_owned(), analyzer.to_owned(), state.to_owned())
}

fn command(words: &[&str]) -> Command {
    let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
    crate::cli::runtime::parse(&words)
        .expect("arguments")
        .command
        .expect("a command")
}

#[test]
fn the_status_is_read_while_another_process_holds_the_case() {
    let case = case();
    // What the desktop app or a case backend holds while the case is open.
    let _held = CaseLock::acquire(case.path()).expect("case lock");
    let value = listed(
        &source(case.path()),
        &StatusArgs::default(),
        &Detected::new(),
    );
    assert_eq!(
        outline(&value),
        vec![
            row(LINUX, "org.test.linux/usb", "failed"),
            row(LINUX, "org.test.linux/users", "published"),
        ]
    );
    let users = &value["items"][1];
    assert_eq!(
        (
            users["runId"].clone(),
            users["recordCount"].clone(),
            users["recordTypes"].clone(),
            users["task"]["id"].clone(),
            users["target"]["label"].clone(),
        ),
        (
            json!("run_users"),
            json!(2),
            json!([{ "recordType": "test.user", "label": "用户", "count": 2 }]),
            json!("plugin:1"),
            json!("Linux · part:1"),
        )
    );
    assert_eq!(
        (value["evidence"].clone(), value["summary"].clone()),
        (
            json!([{ "alias": IMAGE, "targets": "recorded" }]),
            json!({
                "published": 1, "running": 0, "queued": 0, "failed": 1,
                "cancelled": 0, "notRun": 0, "unavailable": 0,
            }),
        )
    );
    let text = render(&value);
    for expected in [
        "已发布",
        "test.user 2",
        "已发布 1，失败 1",
        "（img-1 只列出已有任务或运行的目标",
    ] {
        assert!(text.contains(expected), "{expected} in\n{text}");
    }

    // The one-shot path reads the same files.
    let Command::Analyze(args) = command(&["analyze", "status"]) else {
        panic!("analyze status");
    };
    assert!(read_case_files(case.path(), &Command::Analyze(args)).is_ok());
}

#[test]
fn identified_targets_list_what_never_ran_and_filters_narrow_the_list() {
    let case = case();
    let source = source(case.path());
    let detected = Detected::from([(
        ImageId::from(IMAGE.to_owned()),
        vec![LocatedTarget {
            id: "linux@part:3".to_owned(),
            kind: "os.linux".to_owned(),
            label: "Debian · part:3".to_owned(),
            parent: None,
        }],
    )]);
    let value = listed(&source, &StatusArgs::default(), &detected);
    assert_eq!(
        outline(&value),
        vec![
            row("linux@part:3", "org.test.linux/usb", "notRun"),
            row("linux@part:3", "org.test.linux/users", "notRun"),
            row(LINUX, "org.test.linux/usb", "failed"),
            row(LINUX, "org.test.linux/users", "published"),
        ]
    );
    assert_eq!(
        value["evidence"],
        json!([{ "alias": IMAGE, "targets": "detected" }])
    );
    // What is left to run on one target.
    let left = listed(
        &source,
        &StatusArgs {
            target: Some(LINUX.to_owned()),
            states: vec![StateFilter::NotRun, StateFilter::Failed],
            ..StatusArgs::default()
        },
        &detected,
    );
    assert_eq!(
        (outline(&left), left["summary"]["failed"].clone()),
        (vec![row(LINUX, "org.test.linux/usb", "failed")], json!(1))
    );
    let other = listed(
        &source,
        &StatusArgs {
            plugin: Some("org.test.other".to_owned()),
            ..StatusArgs::default()
        },
        &detected,
    );
    assert_eq!(outline(&other), Vec::new());
    assert!(render(&other).contains("（没有分析器或分析结果）"));
}

#[test]
fn states_read_with_progress_and_what_became_of_published_results() {
    let job = |state: &str, task: Value, stale: bool| json!({ "state": state, "task": task, "stale": stale });
    assert_eq!(
        [
            job(
                "running",
                json!({ "status": "running", "progress": 40 }),
                false
            ),
            job("published", json!({ "status": "success" }), false),
            job("published", json!({ "status": "failed" }), true),
            job("published", json!({ "status": "cancel" }), false),
            job("notRun", Value::Null, false),
        ]
        .iter()
        .map(state_text)
        .collect::<Vec<_>>(),
        vec![
            "运行中 40%",
            "已发布",
            "已发布（重跑失败，依赖已更新）",
            "已发布（重跑已取消）",
            "未运行",
        ]
    );
}

#[test]
fn only_the_status_without_detect_reads_the_case_files() {
    let status = command(&["analyze", "status", "--state", "notRun,failed"]);
    assert!(reads_case_files(&status));
    let Command::Analyze(AnalyzeArgs {
        command: AnalyzeCommand::Status(args),
    }) = &status
    else {
        panic!("analyze status");
    };
    assert_eq!(args.states, vec![StateFilter::NotRun, StateFilter::Failed]);
    assert!(!reads_case_files(&command(&[
        "analyze", "status", "--detect"
    ])));
    assert!(!reads_case_files(&command(&["analyze", "ls"])));
    assert!(reads_case_files(&command(&["results", "ls"])));
}
