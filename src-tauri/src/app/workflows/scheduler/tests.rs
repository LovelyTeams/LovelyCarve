//! The task runner end to end: a plugin built with the SDK, served over LPP
//! frames in this process, analyzes a folder evidence through the
//! scheduler; its records are published, re-runs replace them and task
//! deletion removes them.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use lovelycarve_plugin::{
    abi::{HostApiV1, PluginApiV1},
    runtime, Analyzer, Detector, Error, PackageInfo, Plugin, Record, Run, Timestamp,
};
use parking_lot::RwLock;

use super::PluginTaskRunner;
use crate::core::{
    analysis::{
        identify::targets::TargetCache,
        results::{
            analysis_query::{self, AnalysisRecordsQuery, AnalysisTreeEvidence},
            models::AnalysisRecord,
            record_query,
        },
    },
    extensions::{
        plugin::{evidence_targets, PluginManager},
        task_scheduler::{
            FunctionRegistry, LocatedTarget, SchedTaskRecord, SchedTaskStatus, SchedulerConfig,
            TaskParams, TaskRunner, TaskScheduler,
        },
    },
    filesystem::evidence_session::EvidenceSession,
};

const PLUGIN_ID: &str = "org.test.e2e";

#[derive(Record)]
#[record(id = "e2e.user", label = "用户", title = "{name}")]
struct User {
    #[field(label = "用户名", key)]
    name: String,
    #[field(label = "UID")]
    uid: i64,
    #[field(label = "最后登录", timeline = "login")]
    last_login: Option<Timestamp>,
}

#[derive(Record)]
#[record(id = "e2e.hostfile", label = "主机名文件")]
struct HostFile {
    #[field(label = "内容", key)]
    content: String,
}

#[derive(Record)]
#[record(id = "e2e.line", label = "行")]
struct Line {
    #[field(label = "序号", key)]
    index: i64,
}

#[derive(Record)]
#[record(id = "e2e.release", label = "系统版本")]
struct Release {
    #[field(label = "产品", key)]
    product: String,
}

#[derive(Record)]
#[record(id = "e2e.profile", label = "配置")]
struct Profile {
    #[field(label = "名称", key)]
    name: String,
    #[field(label = "所在系统")]
    parent: String,
    #[field(label = "主机名")]
    hostname: String,
}

/// `SystemVersion.plist` of an iPhone file-system extraction.
const IOS_SYSTEM_VERSION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>ProductName</key><string>iPhone OS</string>
<key>ProductVersion</key><string>17.4</string>
</dict></plist>
"#;

/// More than LPP v1's 10 000-record result cap, over many emit batches.
const BULK_RECORDS: i64 = 25_000;

fn users(run: &Run) -> lovelycarve_plugin::Result<()> {
    let view = run.require_view()?;
    let passwd = view
        .open("etc/passwd")?
        .ok_or_else(|| Error::not_found("etc/passwd"))?;
    for (index, line) in passwd.read_lines(1 << 20)?.iter().enumerate() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 7 {
            run.warn_file(
                &passwd,
                "MALFORMED_LINE",
                format!("第 {} 行字段不足", index + 1),
            )?;
            continue;
        }
        run.record(&User {
            name: fields[0].to_owned(),
            uid: fields[2].parse().unwrap_or(-1),
            last_login: (fields[0] == "root")
                .then(|| Timestamp::parse("2024-04-01T10:00:00+08:00"))
                .flatten(),
        })
        .from(&passwd)
        .note(format!("第 {} 行", index + 1))
        .emit()?;
    }
    if let Some(hostname) = view.read_text("etc/hostname", 256)? {
        run.provide("hostname", hostname.trim())?;
    }
    run.set_summary(format!("{} records", run.emitted()));
    Ok(())
}

fn host_files(run: &Run) -> lovelycarve_plugin::Result<()> {
    for input in run.inputs() {
        run.record(&HostFile {
            content: input.read_text(256)?.trim().to_owned(),
        })
        .from(input)
        .emit()?;
    }
    Ok(())
}

fn bulk(run: &Run) -> lovelycarve_plugin::Result<()> {
    for index in 0..BULK_RECORDS {
        run.emit(&Line { index })?;
    }
    Ok(())
}

fn ios_release(run: &Run) -> lovelycarve_plugin::Result<()> {
    let view = run.require_view()?;
    let plist = view
        .open("System/Library/CoreServices/SystemVersion.plist")?
        .ok_or_else(|| Error::not_found("SystemVersion.plist"))?;
    let text = plist.read_text(64 * 1024)?;
    let product = if text.contains("iPhone OS") {
        "iPhone OS"
    } else {
        "unknown"
    };
    run.record(&Release {
        product: product.to_owned(),
    })
    .from(&plist)
    .emit()
}

/// Runs on a target the `app.demo` detector found: its inputs resolve under
/// the target's directory, and the facts of its system come along.
fn profile(run: &Run) -> lovelycarve_plugin::Result<()> {
    let target = run.target();
    for input in run.inputs() {
        run.record(&Profile {
            name: input.read_text(64)?.trim().to_owned(),
            parent: target.parent.clone().unwrap_or_default(),
            hostname: run.profile().hostname().unwrap_or_default().to_owned(),
        })
        .from(input)
        .emit()?;
    }
    Ok(())
}

fn e2e_plugin() -> Plugin {
    let icon = lovelycarve_plugin::icon::EXAMPLE_ICON;
    Plugin::new(PLUGIN_ID)
        .name("端到端")
        .icon(icon)
        .schema(User::schema().icon(icon))
        .schema(HostFile::schema().icon(icon))
        .schema(Line::schema().icon(icon))
        .schema(Release::schema().icon(icon))
        .schema(Profile::schema().icon(icon))
        .detector(
            Detector::new("app.demo")
                .on("os.linux")
                .roots(["home/*/.demo/*"])
                .marker("prefs.json")
                .label("Demo {1}/{2}"),
        )
        .analyzer(
            Analyzer::new("ios_release", ios_release)
                .label("iOS 版本")
                .target("os.ios")
                .emits_type(Release::TYPE),
        )
        .analyzer(
            Analyzer::new("profile", profile)
                .label("配置")
                .target("app.demo")
                .inputs(["prefs.json"])
                .emits_type(Profile::TYPE),
        )
        .analyzer(
            Analyzer::new("users", users)
                .label("用户")
                .target("os.linux")
                .category("baseinfo")
                .emits_type(User::TYPE)
                .provides(["hostname"]),
        )
        .analyzer(
            Analyzer::new("hosts", host_files)
                .label("主机名文件")
                .target("evidence")
                .emits_type(HostFile::TYPE)
                .inputs(["**/hostname"]),
        )
        .analyzer(
            Analyzer::new("bulk", bulk)
                .label("批量")
                .target("evidence")
                .emits_type(Line::TYPE),
        )
}

const PACKAGE: PackageInfo = PackageInfo {
    version: "1.0.0",
    license: None,
};

unsafe extern "C" fn e2e_entry(host: *const HostApiV1, plugin: *mut PluginApiV1) -> i32 {
    unsafe { runtime::entry(host, plugin, e2e_plugin, PACKAGE) }
}

/// The `plugin.json` the build writes next to the library.
fn manifest() -> String {
    let mut descriptor = e2e_plugin().descriptor(&PACKAGE);
    descriptor.library = "e2e".to_owned();
    serde_json::to_string_pretty(&descriptor).expect("descriptor")
}

struct Fixture {
    directory: tempfile::TempDir,
    image: Arc<EvidenceSession>,
    scheduler: TaskScheduler,
    manager: Arc<PluginManager>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_files(&[]).await
    }

    /// The folder evidence plus `extra` files (paths below the folder).
    async fn with_files(extra: &[(&str, &str)]) -> Self {
        let directory = tempfile::tempdir().expect("fixture");
        let evidence = directory.path().join("evidence");
        let root = evidence.join("kali-root");
        write(
            &root.join("etc/os-release"),
            "NAME=\"Kali GNU/Linux\"\nVERSION=\"2024.1\"\nID=kali\n",
        );
        write(
            &root.join("etc/passwd"),
            "root:x:0:0:root:/root:/bin/bash\nbroken\nkali:x:1000:1000::/home/kali:/bin/zsh\n",
        );
        write(&root.join("etc/hostname"), "forensic-box\n");
        // What the `app.demo` detector finds: one profile with its marker,
        // one directory without.
        write(&root.join("home/kali/.demo/main/prefs.json"), "main\n");
        write(&root.join("home/kali/.demo/stale/notes.txt"), "no marker\n");
        for (path, content) in extra {
            write(&evidence.join(path), content);
        }
        let package = directory.path().join("package");
        write(&package.join("plugin.json"), &manifest());
        let image = Arc::new(EvidenceSession::open(&evidence).expect("folder evidence"));

        let manager = Arc::new(PluginManager::discover(&[package], None).expect("discover"));
        manager.serve_in_process(PLUGIN_ID, e2e_entry);
        let plugins = Arc::new(RwLock::new(Some(Arc::clone(&manager))));
        let images = Arc::new(tokio::sync::Mutex::new(HashMap::from([(
            image.id.clone(),
            Arc::clone(&image),
        )])));
        let targets = Arc::new(TargetCache::default());
        let registry_manager = Arc::clone(&manager);
        let runner_targets = Arc::clone(&targets);
        let scheduler = TaskScheduler::new(
            SchedulerConfig {
                dispatch_interval: Duration::from_secs(3600),
                check_interval: Duration::from_secs(3600),
                offline_timeout: Duration::from_secs(3600),
                update_timeout: Duration::from_secs(3600),
                post_action_debounce: Duration::from_millis(1),
                ..SchedulerConfig::default()
            },
            Arc::new(move || FunctionRegistry::from_definitions(&registry_manager.definitions())),
            Arc::new(move |case_dir: &Path| {
                Arc::new(PluginTaskRunner::new(
                    Arc::clone(&images),
                    Arc::clone(&plugins),
                    Arc::clone(&runner_targets),
                    case_dir.to_owned(),
                )) as Arc<dyn TaskRunner>
            }),
        );
        let source_image = Arc::clone(&image);
        let source_manager = Arc::clone(&manager);
        scheduler.set_targets_source(move |image_id| {
            if image_id != source_image.id {
                return Vec::new();
            }
            evidence_targets(&targets, &source_image, &source_manager.definitions())
                .entries()
                .into_iter()
                .map(|entry| LocatedTarget {
                    id: entry.id,
                    kind: entry.kind,
                    label: entry.label,
                    parent: entry.parent,
                })
                .collect()
        });
        let case_dir = directory.path().join("case");
        std::fs::create_dir_all(&case_dir).expect("case directory");
        let ledger = crate::core::casework::case_ledger::test_support::ledger(&case_dir);
        crate::core::casework::case_ledger_evidence::test_support::add(&ledger, &image.id);
        drop(ledger);
        scheduler
            .bind_case(&case_dir.join("case.db"), case_dir.clone())
            .await
            .expect("bind case");
        Self {
            directory,
            image,
            scheduler,
            manager,
        }
    }

    fn case_dir(&self) -> std::path::PathBuf {
        self.directory.path().join("case")
    }

    async fn create(&self, function: &str, params: TaskParams) -> SchedTaskRecord {
        let scheduler = self.scheduler.clone();
        let image_id = self.image.id.clone();
        let function = function.to_owned();
        tokio::task::spawn_blocking(move || scheduler.create_task(&function, &image_id, params))
            .await
            .expect("create task thread")
            .expect("create task")
            .into_record()
    }

    async fn finish(&self, task: &SchedTaskRecord) -> SchedTaskRecord {
        for _ in 0..600 {
            self.scheduler.dispatch_tick().await;
            let current = self.scheduler.get(task.id).expect("task");
            if current.status.is_terminal() {
                return current;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("task {} did not finish", task.id);
    }

    /// The folder's Linux system: found in a directory one level below the
    /// folder's root.
    fn system_id(&self) -> String {
        "linux@root/kali-root".to_owned()
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("directories");
    std::fs::write(path, content).expect("fixture file");
}

#[tokio::test(flavor = "multi_thread")]
async fn system_runs_publish_typed_records_with_provenance_and_facts() {
    let fixture = Fixture::new().await;
    let systems = TargetCache::default().systems(&fixture.image);
    assert_eq!(
        systems
            .iter()
            .map(|system| system.id.as_str())
            .collect::<Vec<_>>(),
        vec![fixture.system_id().as_str()]
    );
    let task = fixture
        .create(
            "org.test.e2e/users",
            TaskParams {
                system_id: Some(fixture.system_id()),
                ..TaskParams::default()
            },
        )
        .await;
    assert_eq!(
        task.params.target_label.as_deref(),
        Some(systems[0].label.as_str())
    );
    let finished = fixture.finish(&task).await;
    assert_eq!(
        finished.status,
        SchedTaskStatus::Success,
        "{:?}",
        finished.info.error
    );
    let result = finished.result.expect("result");
    assert_eq!(result.record_count, 3, "two users and the hostname fact");
    assert_eq!(result.warning_count, 1);
    assert_eq!(result.timeline_count, 1);
    assert_eq!(result.summary.as_deref(), Some("3 records"));
    let run_id = result.run_id.expect("published run");

    let case_dir = fixture.case_dir();
    let tree = analysis_query::analysis_tree(
        &case_dir,
        &[AnalysisTreeEvidence {
            image_id: fixture.image.id.to_string(),
            label: "kali-root".to_owned(),
        }],
    )
    .expect("tree");
    let target = &tree[0].children[0];
    assert_eq!(
        (target.kind, target.label.as_str()),
        ("target", systems[0].label.as_str())
    );
    let class = &target.children[0];
    assert_eq!(class.type_name, "baseinfo");
    assert_eq!(
        class
            .children
            .iter()
            .map(|node| (
                node.artifact_type.as_str(),
                node.child_count,
                node.run_id.as_str(),
                node.warning_count,
                node.legacy
            ))
            .collect::<Vec<_>>(),
        vec![("e2e.user", 2, run_id.as_str(), 1, false)],
        "record types carry their run; profile facts are not a result item"
    );

    let page = analysis_query::records_page(
        &case_dir,
        &AnalysisRecordsQuery {
            image_id: &fixture.image.id,
            run_id: &run_id,
            record_type: "e2e.user",
            legacy: false,
            keyword: None,
            filters: Vec::new(),
            bcp_scope: None,
            group: None,
            sort: Some("uid"),
            descending: true,
            skip: 0,
            limit: 10,
        },
    )
    .expect("page");
    assert_eq!(page.total, 2);
    assert_eq!(
        page.columns
            .iter()
            .map(|column| (column.id.as_str(), column.kind))
            .collect::<Vec<_>>(),
        vec![
            ("name", "text"),
            ("uid", "int"),
            ("last_login", "timestamp")
        ]
    );
    let kali = &page.items[0];
    assert_eq!(kali.title, "kali");
    assert_eq!(kali.values["uid"], 1000);
    let source = &kali.sources[0];
    assert_eq!(
        (
            source.root.as_deref(),
            source.path.as_deref(),
            source.note.as_deref()
        ),
        (Some("root"), Some("kali-root/etc/passwd"), Some("第 3 行"))
    );
    assert!(
        source.node_id.is_some(),
        "the source can be located in the file tree"
    );

    let audit = analysis_query::run_audit(&case_dir, &fixture.image.id, &run_id)
        .expect("audit")
        .expect("run");
    assert_eq!(audit.warnings[0].code, "MALFORMED_LINE");
    assert_eq!(audit.warnings[0].path.as_deref(), Some("etc/passwd"));
    assert_eq!(audit.target.id, fixture.system_id());
    let mut opened: Vec<&str> = audit
        .inputs
        .iter()
        .map(|input| input.path.as_str())
        .collect();
    opened.sort_unstable();
    assert_eq!(
        (opened, audit.input_count),
        (vec!["etc/hostname", "etc/passwd"], 2),
        "the audit lists the files the run opened"
    );

    let connection = record_query::open(&case_dir, &fixture.image.id)
        .expect("records")
        .expect("records.db");
    let facts =
        record_query::profile_facts(&connection, &[fixture.system_id().as_str()]).expect("facts");
    assert_eq!(facts["hostname"], "forensic-box");

    // A second run of the same job replaces the first.
    let again = fixture
        .create(
            "org.test.e2e/users",
            TaskParams {
                system_id: Some(fixture.system_id()),
                ..TaskParams::default()
            },
        )
        .await;
    let again = fixture.finish(&again).await;
    let second_run = again.result.and_then(|result| result.run_id).expect("run");
    assert_ne!(second_run, run_id);
    let runs = record_query::published_runs(&connection).expect("runs");
    assert_eq!(
        runs.iter()
            .map(|run| run.run_id.as_str())
            .collect::<Vec<_>>(),
        vec![second_run.as_str()]
    );
    // The replaced run keeps its audit, without records.
    let replaced = record_query::run_audit(&connection, &run_id)
        .expect("audit")
        .expect("superseded run");
    assert_eq!(replaced.state, "superseded");

    // Deleting the task removes its run.
    fixture.scheduler.remove(again.id).await.expect("remove");
    assert!(record_query::published_runs(&connection)
        .expect("runs")
        .is_empty());
    fixture.scheduler.unbind_case().await;
    fixture.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rerunning_one_analyzer_leaves_the_others_results_alone() {
    let fixture = Fixture::new().await;
    let on_system = || TaskParams {
        system_id: Some(fixture.system_id()),
        ..TaskParams::default()
    };
    let run_of = |task: SchedTaskRecord| task.result.and_then(|result| result.run_id);
    let users = fixture.create("org.test.e2e/users", on_system()).await;
    let first_users = run_of(fixture.finish(&users).await).expect("users run");
    let hosts = fixture
        .create("org.test.e2e/hosts", TaskParams::default())
        .await;
    let hosts = run_of(fixture.finish(&hosts).await).expect("hosts run");

    let again = fixture.create("org.test.e2e/users", on_system()).await;
    let second_users = run_of(fixture.finish(&again).await).expect("users rerun");

    let connection = record_query::open(&fixture.case_dir(), &fixture.image.id)
        .expect("records")
        .expect("records.db");
    let mut published: Vec<String> = record_query::published_runs(&connection)
        .expect("runs")
        .into_iter()
        .map(|run| run.run_id)
        .collect();
    published.sort_unstable();
    let mut expected = vec![hosts.clone(), second_users];
    expected.sort_unstable();
    assert_eq!(published, expected);
    assert_eq!(
        record_query::run_audit(&connection, &first_users)
            .expect("audit")
            .expect("run")
            .state,
        "superseded"
    );
    let page = analysis_query::records_page(
        &fixture.case_dir(),
        &AnalysisRecordsQuery {
            image_id: &fixture.image.id,
            run_id: &hosts,
            record_type: "e2e.hostfile",
            legacy: false,
            keyword: None,
            filters: Vec::new(),
            bcp_scope: None,
            group: None,
            sort: None,
            descending: false,
            skip: 0,
            limit: 10,
        },
    )
    .expect("page");
    assert_eq!(page.total, 1, "the other analyzer keeps its records");
    fixture.scheduler.unbind_case().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn evidence_runs_get_their_declared_inputs_under_every_volume() {
    let fixture = Fixture::new().await;
    let task = fixture
        .create("org.test.e2e/hosts", TaskParams::default())
        .await;
    let finished = fixture.finish(&task).await;
    assert_eq!(
        finished.status,
        SchedTaskStatus::Success,
        "{:?}",
        finished.info.error
    );
    let run_id = finished
        .result
        .and_then(|result| result.run_id)
        .expect("run");
    let page = analysis_query::records_page(
        &fixture.case_dir(),
        &AnalysisRecordsQuery {
            image_id: &fixture.image.id,
            run_id: &run_id,
            record_type: "e2e.hostfile",
            legacy: false,
            keyword: Some("FORENSIC"),
            filters: Vec::new(),
            bcp_scope: None,
            group: None,
            sort: None,
            descending: false,
            skip: 0,
            limit: 10,
        },
    )
    .expect("page");
    assert_eq!(page.total, 1, "keywords match ASCII case-insensitively");
    assert_eq!(page.items[0].values["content"], "forensic-box");
    let audit = analysis_query::run_audit(&fixture.case_dir(), &fixture.image.id, &run_id)
        .expect("audit")
        .expect("run");
    assert_eq!(audit.input_count, 1);
    assert_eq!(audit.inputs[0].path, "root/kali-root/etc/hostname");
    fixture.scheduler.unbind_case().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_beyond_the_old_result_cap_publish_every_record() {
    let fixture = Fixture::new().await;
    let task = fixture
        .create("org.test.e2e/bulk", TaskParams::default())
        .await;
    let finished = fixture.finish(&task).await;
    assert_eq!(
        finished.status,
        SchedTaskStatus::Success,
        "{:?}",
        finished.info.error
    );
    let result = finished.result.expect("result");
    assert_eq!(result.record_count, BULK_RECORDS as u64);
    let run_id = result.run_id.expect("run");
    let last = analysis_query::records_page(
        &fixture.case_dir(),
        &AnalysisRecordsQuery {
            image_id: &fixture.image.id,
            run_id: &run_id,
            record_type: "e2e.line",
            legacy: false,
            keyword: None,
            filters: Vec::new(),
            bcp_scope: None,
            group: None,
            sort: Some("index"),
            descending: true,
            skip: 0,
            limit: 1,
        },
    )
    .expect("page");
    assert_eq!(last.total, BULK_RECORDS as u64);
    assert_eq!(last.items[0].values["index"], BULK_RECORDS - 1);
    fixture.scheduler.unbind_case().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_run_leaves_no_staging_records() {
    let fixture = Fixture::new().await;
    let task = fixture
        .create(
            "org.test.e2e/users",
            TaskParams {
                system_id: Some(fixture.system_id()),
                ..TaskParams::default()
            },
        )
        .await;
    fixture.scheduler.cancel(task.id).await.expect("cancel");
    fixture.scheduler.dispatch_tick().await;
    assert_eq!(
        fixture.scheduler.get(task.id).expect("task").status,
        SchedTaskStatus::Cancel
    );
    if let Some(connection) =
        record_query::open(&fixture.case_dir(), &fixture.image.id).expect("records")
    {
        let staging: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM run WHERE state = 'staging'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(staging, 0);
    }
    fixture.scheduler.unbind_case().await;
}

/// The records of one type a run published.
fn published(fixture: &Fixture, run_id: &str, record_type: &str) -> Vec<AnalysisRecord> {
    analysis_query::records_page(
        &fixture.case_dir(),
        &AnalysisRecordsQuery {
            image_id: &fixture.image.id,
            run_id,
            record_type,
            legacy: false,
            keyword: None,
            filters: Vec::new(),
            bcp_scope: None,
            group: None,
            sort: None,
            descending: false,
            skip: 0,
            limit: 10,
        },
    )
    .expect("page")
    .items
}

#[tokio::test(flavor = "multi_thread")]
async fn an_os_ios_analyzer_runs_on_an_identified_ios_system() {
    let fixture = Fixture::with_files(&[(
        "iphone-root/System/Library/CoreServices/SystemVersion.plist",
        IOS_SYSTEM_VERSION,
    )])
    .await;
    let targets = evidence_targets(
        &TargetCache::default(),
        &fixture.image,
        &fixture.manager.definitions(),
    )
    .entries();
    // Identification names its systems as before; iOS needs no allowlist.
    let systems: Vec<(&str, &str)> = targets
        .iter()
        .filter(|target| target.system.is_some())
        .map(|target| (target.kind.as_str(), target.id.as_str()))
        .collect();
    assert_eq!(
        systems,
        vec![
            ("os.ios", "ios@root/iphone-root"),
            ("os.linux", "linux@root/kali-root"),
        ]
    );
    let task = fixture
        .create(
            "org.test.e2e/ios_release",
            TaskParams {
                system_id: Some("ios@root/iphone-root".to_owned()),
                ..TaskParams::default()
            },
        )
        .await;
    let finished = fixture.finish(&task).await;
    assert_eq!(
        finished.status,
        SchedTaskStatus::Success,
        "{:?}",
        finished.info.error
    );
    let run_id = finished
        .result
        .and_then(|result| result.run_id)
        .expect("run");
    let records = published(&fixture, &run_id, "e2e.release");
    assert_eq!(records[0].values["product"], "iPhone OS");
    let audit = analysis_query::run_audit(&fixture.case_dir(), &fixture.image.id, &run_id)
        .expect("audit")
        .expect("run");
    assert_eq!(
        (audit.target.kind.as_str(), audit.target.id.as_str()),
        ("os.ios", "ios@root/iphone-root")
    );

    // An analyzer of another kind is refused on the iOS system.
    let scheduler = fixture.scheduler.clone();
    let image_id = fixture.image.id.clone();
    let refused = tokio::task::spawn_blocking(move || {
        scheduler.create_task(
            "org.test.e2e/users",
            &image_id,
            TaskParams {
                system_id: Some("ios@root/iphone-root".to_owned()),
                ..TaskParams::default()
            },
        )
    })
    .await
    .expect("thread");
    assert!(refused.is_err(), "os.linux does not run on iOS");
    fixture.scheduler.unbind_case().await;
    fixture.manager.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn detectors_find_app_targets_that_analyzers_run_under() {
    let fixture = Fixture::new().await;
    let targets = evidence_targets(
        &TargetCache::default(),
        &fixture.image,
        &fixture.manager.definitions(),
    )
    .entries();
    let found: Vec<(&str, &str, Option<&str>, &str, &str)> = targets
        .iter()
        .filter(|target| target.detector.is_some())
        .map(|target| {
            (
                target.kind.as_str(),
                target.id.as_str(),
                target.parent.as_deref(),
                target.root.as_str(),
                target.label.as_str(),
            )
        })
        .collect();
    let app = "app.demo@root/kali-root/home/kali/.demo/main";
    assert_eq!(
        found,
        vec![(
            "app.demo",
            app,
            Some("linux@root/kali-root"),
            "home/kali/.demo/main",
            "Demo kali/main"
        )],
        "only the directory holding the marker is a target"
    );

    // The system's facts reach the analyzers of what is found in it.
    let users = fixture
        .create(
            "org.test.e2e/users",
            TaskParams {
                system_id: Some(fixture.system_id()),
                ..TaskParams::default()
            },
        )
        .await;
    assert_eq!(
        fixture.finish(&users).await.status,
        SchedTaskStatus::Success
    );
    let task = fixture
        .create(
            "org.test.e2e/profile",
            TaskParams {
                system_id: Some(app.to_owned()),
                ..TaskParams::default()
            },
        )
        .await;
    assert_eq!(task.params.target_label.as_deref(), Some("Demo kali/main"));
    let finished = fixture.finish(&task).await;
    assert_eq!(
        finished.status,
        SchedTaskStatus::Success,
        "{:?}",
        finished.info.error
    );
    let run_id = finished
        .result
        .and_then(|result| result.run_id)
        .expect("run");
    let records = published(&fixture, &run_id, "e2e.profile");
    assert_eq!(records.len(), 1);
    let profile = &records[0];
    assert_eq!(
        (
            &profile.values["name"],
            &profile.values["parent"],
            &profile.values["hostname"]
        ),
        (
            &serde_json::json!("main"),
            &serde_json::json!("linux@root/kali-root"),
            &serde_json::json!("forensic-box")
        )
    );
    let source = &profile.sources[0];
    assert_eq!(
        (source.root.as_deref(), source.path.as_deref()),
        (
            Some("root"),
            Some("kali-root/home/kali/.demo/main/prefs.json")
        )
    );
    let audit = analysis_query::run_audit(&fixture.case_dir(), &fixture.image.id, &run_id)
        .expect("audit")
        .expect("run");
    assert_eq!(
        (audit.target.kind.as_str(), audit.target.id.as_str()),
        ("app.demo", app)
    );

    // In the result tree the found target is a target of its own.
    let tree = analysis_query::analysis_tree(
        &fixture.case_dir(),
        &[AnalysisTreeEvidence {
            image_id: fixture.image.id.to_string(),
            label: "kali-root".to_owned(),
        }],
    )
    .expect("tree");
    let labels: Vec<&str> = tree[0]
        .children
        .iter()
        .map(|target| target.label.as_str())
        .collect();
    assert!(labels.contains(&"Demo kali/main"), "{labels:?}");
    fixture.scheduler.unbind_case().await;
    fixture.manager.shutdown().await;
}

/// End-to-end analysis of a Linux image using the real lc-plugin-host and linuxinfo library.
/// Requires artifacts from `just build-plugins` and a disk image identified by
/// `LOVELYCARVE_TEST_LINUX_IMAGE`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "set LOVELYCARVE_TEST_LINUX_IMAGE to a Linux disk image to run"]
async fn linuxinfo_analyzes_every_linux_system_of_a_real_image() {
    let plugins_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("plugins");
    let manager = Arc::new(PluginManager::discover(&[plugins_root], None).expect("discover"));
    let image_path = std::env::var("LOVELYCARVE_TEST_LINUX_IMAGE").expect("test image env");
    let image = Arc::new(EvidenceSession::open(Path::new(&image_path)).expect("open image"));
    let cache = Arc::new(TargetCache::default());
    let detected = cache.systems(&image);
    println!("systems: {:#?}", detected);
    let images = Arc::new(tokio::sync::Mutex::new(HashMap::from([(
        image.id.clone(),
        Arc::clone(&image),
    )])));
    let plugins = Arc::new(RwLock::new(Some(Arc::clone(&manager))));
    let registry_manager = Arc::clone(&manager);
    let runner_targets = Arc::clone(&cache);
    let scheduler = TaskScheduler::new(
        SchedulerConfig {
            dispatch_interval: Duration::from_secs(3600),
            check_interval: Duration::from_secs(3600),
            ..SchedulerConfig::default()
        },
        Arc::new(move || FunctionRegistry::from_definitions(&registry_manager.definitions())),
        Arc::new(move |case_dir: &Path| {
            Arc::new(PluginTaskRunner::new(
                Arc::clone(&images),
                Arc::clone(&plugins),
                Arc::clone(&runner_targets),
                case_dir.to_owned(),
            )) as Arc<dyn TaskRunner>
        }),
    );
    let targets: Vec<LocatedTarget> = evidence_targets(&cache, &image, &manager.definitions())
        .entries()
        .into_iter()
        .map(|entry| LocatedTarget {
            id: entry.id,
            kind: entry.kind,
            label: entry.label,
            parent: entry.parent,
        })
        .collect();
    let source_id = image.id.clone();
    scheduler.set_targets_source(move |image_id| {
        if image_id == source_id {
            targets.clone()
        } else {
            Vec::new()
        }
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = crate::core::casework::case_ledger::test_support::ledger(dir.path());
    crate::core::casework::case_ledger_evidence::test_support::add(&ledger, &image.id);
    drop(ledger);
    scheduler
        .bind_case(&dir.path().join("case.db"), dir.path().to_owned())
        .await
        .expect("bind case");
    let functions: Vec<String> = manager
        .definition("org.lovelycarve.linuxinfo")
        .expect("linuxinfo package")
        .manifest
        .analyzers
        .iter()
        .map(|analyzer| format!("org.lovelycarve.linuxinfo/{}", analyzer.id))
        .collect();
    let started = std::time::Instant::now();
    let mut tasks = Vec::new();
    for system in detected.iter().filter(|system| system.family == "linux") {
        for function in &functions {
            let scheduler = scheduler.clone();
            let image_id = image.id.clone();
            let system_id = system.id.clone();
            let function = function.clone();
            tasks.push(
                tokio::task::spawn_blocking(move || {
                    scheduler.create_task(
                        &function,
                        &image_id,
                        TaskParams {
                            system_id: Some(system_id),
                            ..TaskParams::default()
                        },
                    )
                })
                .await
                .expect("thread")
                .expect("create")
                .into_record(),
            );
        }
    }
    assert!(!tasks.is_empty(), "no Linux system was detected");
    let deadline = started + Duration::from_secs(600);
    loop {
        scheduler.dispatch_tick().await;
        if tasks
            .iter()
            .all(|task| scheduler.get(task.id).expect("task").status.is_terminal())
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "tasks still running");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("linuxinfo took {:?}", started.elapsed());
    let connection = record_query::open(dir.path(), &image.id)
        .expect("records")
        .expect("records.db");
    for task in &tasks {
        let finished = scheduler.get(task.id).expect("task");
        assert_eq!(
            finished.status,
            SchedTaskStatus::Success,
            "{:?}",
            finished.info.error
        );
        let result = finished.result.clone().expect("result");
        println!(
            "{} timeline: {} warnings: {}",
            finished.params.target_label.clone().unwrap_or_default(),
            result.timeline_count,
            result.warning_count
        );
        let run_id = result.run_id.expect("run");
        for record_type in record_query::run_record_types(&connection, &run_id).expect("types") {
            println!(
                "{} {}: {}",
                finished.params.target_label.clone().unwrap_or_default(),
                record_type.schema.record_type,
                record_type.record_count
            );
        }
    }
    scheduler.unbind_case().await;
    manager.shutdown().await;
}
