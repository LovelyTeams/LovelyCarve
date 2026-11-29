//! A case with in-process plugins and one evidence item, run through the
//! real scheduler and task runner, for end-to-end tests.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use lovelycarve_plugin::{
    abi::{HostApiV1, PluginApiV1},
    PackageInfo, Plugin,
};
use parking_lot::RwLock;

use super::PluginTaskRunner;
use crate::core::{
    analysis::{identify::targets::TargetCache, results::record_query},
    extensions::{
        plugin::{evidence_targets, PluginManager},
        task_scheduler::{
            FunctionRegistry, LocatedTarget, SchedTaskRecord, SchedulerConfig, TaskParams,
            TaskRunner, TaskScheduler,
        },
    },
    filesystem::evidence_session::EvidenceSession,
};

pub(super) const PACKAGE: PackageInfo = PackageInfo {
    version: "1.0.0",
    license: None,
};

/// The C entry point of an in-process plugin.
pub(super) type Entry = unsafe extern "C" fn(*const HostApiV1, *mut PluginApiV1) -> i32;

/// One in-process plugin: its constructor and entry point.
pub(super) struct TestPlugin {
    pub id: &'static str,
    pub plugin: fn() -> Plugin,
    pub entry: Entry,
}

pub(super) struct Bench {
    directory: tempfile::TempDir,
    pub image: Arc<EvidenceSession>,
    pub scheduler: TaskScheduler,
}

pub(super) fn write(path: &Path, content: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("directories");
    std::fs::write(path, content).expect("fixture file");
}

impl Bench {
    /// A case holding the evidence at `evidence` (inside `directory`),
    /// with `plugins` installed.
    pub async fn new(
        directory: tempfile::TempDir,
        evidence: &Path,
        plugins: &[TestPlugin],
    ) -> Self {
        let mut packages = Vec::new();
        for (index, plugin) in plugins.iter().enumerate() {
            let mut descriptor = (plugin.plugin)().descriptor(&PACKAGE);
            // A declarative package runs on the shared executor: no library.
            if !descriptor.is_declarative() {
                descriptor.library = format!("plugin{index}");
            }
            let path = directory.path().join(format!("package{index}"));
            write(
                &path.join("plugin.json"),
                serde_json::to_string_pretty(&descriptor).expect("descriptor"),
            );
            packages.push(path);
        }
        let image = Arc::new(EvidenceSession::open(evidence).expect("evidence"));
        let manager = Arc::new(PluginManager::discover(&packages, None).expect("discover"));
        for plugin in plugins {
            manager.serve_in_process(plugin.id, plugin.entry);
        }
        let installed = Arc::new(RwLock::new(Some(Arc::clone(&manager))));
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
                    Arc::clone(&installed),
                    Arc::clone(&runner_targets),
                    case_dir.to_owned(),
                )) as Arc<dyn TaskRunner>
            }),
        );
        let source_image = Arc::clone(&image);
        scheduler.set_targets_source(move |image_id| {
            if image_id != source_image.id {
                return Vec::new();
            }
            evidence_targets(&targets, &source_image, &manager.definitions())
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
        }
    }

    pub fn case_dir(&self) -> std::path::PathBuf {
        self.directory.path().join("case")
    }

    pub async fn create(&self, function: &str, params: TaskParams) -> SchedTaskRecord {
        let scheduler = self.scheduler.clone();
        let image_id = self.image.id.clone();
        let function = function.to_owned();
        tokio::task::spawn_blocking(move || scheduler.create_task(&function, &image_id, params))
            .await
            .expect("create task thread")
            .expect("create task")
            .into_record()
    }

    pub async fn finish(&self, task: &SchedTaskRecord) -> SchedTaskRecord {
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

    /// The tasks of `function`, oldest first.
    pub fn tasks_of(&self, function: &str) -> Vec<SchedTaskRecord> {
        self.scheduler
            .list_for_image(Some(&self.image.id), true)
            .expect("tasks")
            .into_iter()
            .filter(|task| task.name == function)
            .collect()
    }

    pub fn connection(&self) -> rusqlite::Connection {
        record_query::open(&self.case_dir(), &self.image.id)
            .expect("records.db")
            .expect("published records")
    }

    /// The published run of a finished task.
    pub fn run_id(task: &SchedTaskRecord) -> String {
        task.result
            .as_ref()
            .and_then(|result| result.run_id.clone())
            .expect("run id")
    }
}
