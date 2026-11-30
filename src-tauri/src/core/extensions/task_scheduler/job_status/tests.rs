use lovelycarve_plugin::schema::RecordSchema;
use serde_json::json;

use super::*;
use crate::core::extensions::{
    plugin::TaskTrigger,
    task_scheduler::{functions::tests::definition, model::TaskInfo},
};

const LINUX: &str = "linux@part:2";
const WINDOWS: &str = "windows@part:3";
const FILE: &str = "ntfs:part:0:42";

/// A Linux plugin (one analyzer reads a type nothing produces), an analyzer
/// of every system, an evidence analyzer and a file analyzer.
fn definitions() -> Vec<PluginDefinition> {
    vec![
        definition(json!({
            "id": "org.test.linux",
            "analyzers": [
                { "id": "users", "label": "用户", "target": "os.linux", "emits": ["linux.user"] },
                { "id": "usb", "label": "USB", "target": "os.linux", "emits": ["linux.usb"] },
                { "id": "hidden", "target": "os.linux", "internal": true },
                {
                    "id": "reader",
                    "target": "os.linux",
                    "reads": [{ "type": "test.nowhere", "fields": [{ "id": "name", "kind": "text" }] }],
                },
            ],
        })),
        definition(json!({
            "id": "org.test.any",
            "analyzers": [{ "id": "hosts", "target": "os.*" }],
        })),
        definition(json!({
            "id": "org.test.evidence",
            "analyzers": [{ "id": "scan", "target": "evidence" }],
        })),
        definition(json!({
            "id": "org.test.files",
            "analyzers": [{ "id": "parse", "target": "file", "extensions": ["db"] }],
        })),
    ]
}

fn detected() -> Vec<LocatedTarget> {
    vec![
        LocatedTarget {
            id: LINUX.to_owned(),
            kind: "os.linux".to_owned(),
            label: "Kali · part:2".to_owned(),
            parent: None,
        },
        LocatedTarget {
            id: WINDOWS.to_owned(),
            kind: "os.windows".to_owned(),
            label: "Windows · part:3".to_owned(),
            parent: None,
        },
    ]
}

fn on_system(id: &str, label: &str) -> TaskParams {
    TaskParams {
        system_id: Some(id.to_owned()),
        target_label: Some(label.to_owned()),
        ..TaskParams::default()
    }
}

fn task(id: i64, function: &str, status: SchedTaskStatus, params: TaskParams) -> SchedTaskRecord {
    let (plugin_id, analyzer) = function.split_once('/').expect("function");
    SchedTaskRecord {
        id,
        name: function.to_owned(),
        display_name: analyzer.to_owned(),
        type_name: "baseinfo".to_owned(),
        evidence_id: 1,
        progress: if status == SchedTaskStatus::Running {
            40
        } else {
            0
        },
        params,
        result: None,
        dependence: String::new(),
        status,
        info: TaskInfo {
            plugin_id: plugin_id.to_owned(),
            analyzer: analyzer.to_owned(),
            image_id: "image-1".to_owned(),
            trigger: TaskTrigger::Manually,
            parent_tid: None,
            error: (status == SchedTaskStatus::Failed).then(|| "读取失败".to_owned()),
        },
        can_pause: false,
        single_instance: true,
        internal: false,
        spend_time_secs: None,
        remain_time_secs: None,
        start_at: None,
        create_at: "2026-11-30T00:00:00Z".to_owned(),
        update_at: format!("2026-11-30T00:00:{id:02}Z"),
    }
}

fn run(function: &str, target: RunTarget, record_types: &[(&str, u64)]) -> RunOutput {
    let (plugin_id, analyzer) = function.split_once('/').expect("function");
    RunOutput {
        run: PublishedRun {
            run_id: format!("run_{analyzer}"),
            job_key: job_key(function, &target.id),
            plugin_id: plugin_id.to_owned(),
            plugin_version: "1.0.0".to_owned(),
            analyzer: analyzer.to_owned(),
            analyzer_name: format!("{analyzer} (run)"),
            category: "baseinfo".to_owned(),
            target,
            summary: None,
            record_count: record_types.iter().map(|(_, count)| count).sum(),
            warning_count: 0,
            synthetic_bytes: 0,
            started_at: "2026-11-29T00:00:00Z".to_owned(),
            finished_at: None,
            published_at: "2026-11-29T00:00:01Z".to_owned(),
            library_sha256: None,
            stale: false,
        },
        record_types: record_types
            .iter()
            .zip(1..)
            .map(|((record_type, count), type_id)| RunRecordType {
                type_id,
                schema: RecordSchema::new(*record_type, "记录"),
                record_count: *count,
            })
            .collect(),
    }
}

fn linux_target() -> RunTarget {
    RunTarget {
        kind: "os.linux".to_owned(),
        id: LINUX.to_owned(),
        label: "Kali · part:2".to_owned(),
    }
}

/// Users published and then failed to run again, USB failed, the scan
/// runs, a file was parsed, and a BCP import was published.
fn history() -> (Vec<SchedTaskRecord>, Vec<RunOutput>) {
    let tasks = vec![
        task(
            1,
            "org.test.linux/users",
            SchedTaskStatus::Success,
            on_system(LINUX, "Kali · part:2"),
        ),
        task(
            2,
            "org.test.linux/usb",
            SchedTaskStatus::Failed,
            on_system(LINUX, "Kali · part:2"),
        ),
        task(
            3,
            "org.test.evidence/scan",
            SchedTaskStatus::Running,
            TaskParams::default(),
        ),
        task(
            4,
            "org.test.files/parse",
            SchedTaskStatus::Success,
            TaskParams {
                node_id: Some(FILE.to_owned()),
                file_name: Some("chat.db".to_owned()),
                ..TaskParams::default()
            },
        ),
        task(
            5,
            "org.test.linux/users",
            SchedTaskStatus::Failed,
            on_system(LINUX, "Kali · part:2"),
        ),
    ];
    let runs = vec![
        run("org.test.linux/users", linux_target(), &[("linux.user", 3)]),
        run(
            "org.test.files/parse",
            RunTarget {
                kind: FILE_TARGET.to_owned(),
                id: FILE.to_owned(),
                label: "chat.db".to_owned(),
            },
            &[("test.parse", 7)],
        ),
        run(
            "org.lovelycarve.bcp/import",
            RunTarget {
                kind: EVIDENCE_TARGET.to_owned(),
                id: String::new(),
                label: String::new(),
            },
            &[("bcp.group_messages", 101), ("bcp.direct_messages", 2)],
        ),
    ];
    (tasks, runs)
}

/// Each job as (target, function, state).
fn outline(statuses: &[JobStatus]) -> Vec<(String, String, JobState)> {
    statuses
        .iter()
        .map(|status| {
            (
                status.target.id.clone(),
                status.function.clone(),
                status.state,
            )
        })
        .collect()
}

fn row(target: &str, function: &str, state: JobState) -> (String, String, JobState) {
    (target.to_owned(), function.to_owned(), state)
}

#[test]
fn jobs_list_every_applicable_analyzer_on_the_identified_targets() {
    let definitions = definitions();
    let detected = detected();
    let (tasks, runs) = history();
    let statuses = job_statuses(&StatusInput {
        definitions: &definitions,
        evidence_label: "nas",
        targets: KnownTargets::Detected(&detected),
        tasks: &tasks,
        runs: &runs,
    });
    assert_eq!(
        outline(&statuses),
        vec![
            row("", "org.lovelycarve.bcp/import", JobState::Published),
            row("", "org.test.evidence/scan", JobState::Running),
            row(LINUX, "org.test.any/hosts", JobState::NotRun),
            row(LINUX, "org.test.linux/reader", JobState::Unavailable),
            row(LINUX, "org.test.linux/usb", JobState::Failed),
            row(LINUX, "org.test.linux/users", JobState::Published),
            row(WINDOWS, "org.test.any/hosts", JobState::NotRun),
            row(FILE, "org.test.files/parse", JobState::Published),
        ]
    );

    // The published run stands; the later task that failed is the latest.
    let users = statuses
        .iter()
        .find(|status| status.function == "org.test.linux/users")
        .expect("users");
    assert_eq!(
        users,
        &JobStatus {
            target: linux_target(),
            function: "org.test.linux/users".to_owned(),
            plugin_id: "org.test.linux".to_owned(),
            analyzer: "users".to_owned(),
            name: "用户".to_owned(),
            state: JobState::Published,
            installed: true,
            unavailable: None,
            run: Some(JobRun {
                run_id: "run_users".to_owned(),
                plugin_version: "1.0.0".to_owned(),
                published_at: "2026-11-29T00:00:01Z".to_owned(),
                record_count: 3,
                warning_count: 0,
                synthetic_bytes: 0,
                stale: false,
            }),
            record_types: vec![JobRecordType {
                record_type: "linux.user".to_owned(),
                label: "记录".to_owned(),
                count: Some(3),
            }],
            task: Some(JobTask {
                id: 5,
                status: SchedTaskStatus::Failed,
                progress: 0,
                error: Some("读取失败".to_owned()),
                updated_at: "2026-11-30T00:00:05Z".to_owned(),
            }),
        }
    );

    // Before a run, the declared record types without counts.
    let usb = statuses
        .iter()
        .find(|status| status.function == "org.test.linux/usb")
        .expect("usb");
    assert_eq!(
        (usb.run.clone(), usb.record_types.clone()),
        (
            None,
            vec![JobRecordType {
                record_type: "linux.usb".to_owned(),
                label: "测试记录".to_owned(),
                count: None,
            }]
        )
    );

    // A run whose analyzer is not installed keeps the name it ran under.
    let import = &statuses[0];
    assert_eq!(
        (
            import.installed,
            import.name.as_str(),
            import.target.label.as_str(),
            import.run.as_ref().map(|run| run.record_count),
        ),
        (false, "import (run)", "nas", Some(103))
    );
}

#[test]
fn without_identified_targets_only_the_recorded_ones_are_listed() {
    let definitions = definitions();
    let (tasks, runs) = history();
    let statuses = job_statuses(&StatusInput {
        definitions: &definitions,
        evidence_label: "nas",
        targets: KnownTargets::Recorded,
        tasks: &tasks,
        runs: &runs,
    });
    assert_eq!(
        outline(&statuses),
        vec![
            row("", "org.lovelycarve.bcp/import", JobState::Published),
            row("", "org.test.evidence/scan", JobState::Running),
            row(LINUX, "org.test.any/hosts", JobState::NotRun),
            row(LINUX, "org.test.linux/reader", JobState::Unavailable),
            row(LINUX, "org.test.linux/usb", JobState::Failed),
            row(LINUX, "org.test.linux/users", JobState::Published),
            row(FILE, "org.test.files/parse", JobState::Published),
        ]
    );

    // A fresh evidence item: only the evidence analyzers.
    let fresh = job_statuses(&StatusInput {
        definitions: &definitions,
        evidence_label: "nas",
        targets: KnownTargets::Recorded,
        tasks: &[],
        runs: &[],
    });
    assert_eq!(
        outline(&fresh),
        vec![row("", "org.test.evidence/scan", JobState::NotRun)]
    );
}

#[test]
fn states_are_written_as_their_json_names() {
    for state in JobState::ALL {
        assert_eq!(
            serde_json::to_value(state).expect("state"),
            json!(state.as_str())
        );
    }
}

#[test]
fn gaps_leave_out_analyzers_with_results_and_unavailable_ones() {
    let registry = FunctionRegistry::from_definitions(&definitions());
    let functions: Vec<SchedFunction> = registry
        .all()
        .iter()
        .filter(|function| function.plugin_id == "org.test.linux" && !function.internal)
        .cloned()
        .collect();
    let (_, runs) = history();
    let published: Vec<PublishedRun> = runs.into_iter().map(|output| output.run).collect();
    let found = gaps(&functions, &on_system(LINUX, "Kali · part:2"), &published);
    assert_eq!(
        (
            found
                .missing
                .iter()
                .map(|function| function.function.as_str())
                .collect::<Vec<_>>(),
            found
                .skipped
                .iter()
                .map(|(function, why)| (function.function.as_str(), why.clone()))
                .collect::<Vec<_>>(),
        ),
        (
            vec!["org.test.linux/usb"],
            vec![
                (
                    "org.test.linux/reader",
                    Skipped::Unavailable {
                        reason: functions
                            .iter()
                            .find(|function| function.analyzer == "reader")
                            .and_then(|function| function.unavailable.clone())
                            .expect("reader is unavailable"),
                    }
                ),
                (
                    "org.test.linux/users",
                    Skipped::Published {
                        run_id: "run_users".to_owned(),
                    }
                ),
            ]
        )
    );

    // On another system nothing has results yet.
    let elsewhere = gaps(
        &functions,
        &on_system(WINDOWS, "Windows · part:3"),
        &published,
    );
    assert_eq!(
        elsewhere
            .missing
            .iter()
            .map(|function| function.analyzer.as_str())
            .collect::<Vec<_>>(),
        vec!["usb", "users"]
    );
}
