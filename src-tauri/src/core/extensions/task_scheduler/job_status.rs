//! Where each job on an evidence item stands, for the CLI's `analyze
//! status` and the analysis overview of `case status`: every analyzer on
//! every target it applies to, and every job a task or a published run
//! names, with the state of its latest task and what its published run
//! holds. Nothing here reads the case or the evidence; callers pass the
//! tasks, the published runs ([`run_outputs`]) and the targets they know.
//!
//! A job is an analyzer on a target of one evidence item. While its latest
//! task has not ended, that task decides its state (`running`, `queued`).
//! After that a published run makes it `published`, whatever later tasks
//! did; without one the latest task's outcome decides (`failed`,
//! `cancelled`). A job with neither is `notRun`, or `unavailable` when its
//! analyzer cannot be scheduled. Analyzers apply to targets as task
//! creation applies them: evidence analyzers to the evidence, target
//! analyzers to the targets of their kind. File analyzers appear only
//! through their tasks and runs, internal analyzers only once they ran.
//!
//! The targets are the evidence, the targets identified on it when the
//! caller has them ([`KnownTargets::Detected`]), and the targets the tasks
//! and runs name. Without the identified ones, an analyzer is listed as not
//! run only on the targets something already ran on.

use std::collections::BTreeMap;

use lovelycarve_plugin::descriptor::{EVIDENCE_TARGET, FILE_TARGET, SYSTEM_NAMESPACE};
use rusqlite::Connection;
use serde::Serialize;

use super::{
    dependence::LocatedTarget,
    functions::{function_name, FunctionRegistry, SchedFunction},
    model::{SchedTaskRecord, SchedTaskStatus, TaskParams},
    upstream::job_key,
};
use crate::core::{
    analysis::{
        identify::targets::kind_of_id,
        results::{
            record_query::{self, PublishedRun, RunRecordType},
            record_store::RunTarget,
        },
    },
    extensions::plugin::{AnalyzerScope, PluginDefinition},
};

/// Where a job stands (see the module docs).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    /// A published run holds its results.
    Published,
    /// Its latest task runs.
    Running,
    /// Its latest task waits to run: to be dispatched, for the producers it
    /// reads, or (offline, or paused in an older case) to be started again.
    Queued,
    /// Its latest task failed, and no run was published.
    Failed,
    /// Its latest task was cancelled, and no run was published.
    Cancelled,
    /// No task and no published run.
    NotRun,
    /// No task and no published run, and the analyzer cannot be scheduled.
    Unavailable,
}

impl JobState {
    pub const ALL: [Self; 7] = [
        Self::Published,
        Self::Running,
        Self::Queued,
        Self::Failed,
        Self::Cancelled,
        Self::NotRun,
        Self::Unavailable,
    ];

    /// The state as JSON writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Running => "running",
            Self::Queued => "queued",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::NotRun => "notRun",
            Self::Unavailable => "unavailable",
        }
    }
}

/// The targets a status knows besides the evidence and those its tasks and
/// runs name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KnownTargets<'a> {
    /// The targets identified on the evidence: the systems, then what the
    /// detectors found.
    Detected(&'a [LocatedTarget]),
    /// None: the targets come from the tasks and runs only.
    Recorded,
}

impl KnownTargets<'_> {
    /// Where the targets came from, as JSON writes it.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Detected(_) => "detected",
            Self::Recorded => "recorded",
        }
    }
}

/// A published run of the evidence and the record types it declared.
#[derive(Clone, Debug, PartialEq)]
pub struct RunOutput {
    pub run: PublishedRun,
    pub record_types: Vec<RunRecordType>,
}

/// The evidence's published runs with the record types each declared.
pub fn run_outputs(connection: &Connection) -> anyhow::Result<Vec<RunOutput>> {
    record_query::published_runs(connection)?
        .into_iter()
        .map(|run| {
            let record_types = record_query::declared_record_types(connection, &run.run_id)?;
            Ok(RunOutput { run, record_types })
        })
        .collect()
}

/// What the status of one evidence item is made of.
pub struct StatusInput<'a> {
    /// The installed packages.
    pub definitions: &'a [PluginDefinition],
    /// What the evidence target is called (the evidence alias).
    pub evidence_label: &'a str,
    pub targets: KnownTargets<'a>,
    /// The evidence's tasks.
    pub tasks: &'a [SchedTaskRecord],
    /// The evidence's published runs.
    pub runs: &'a [RunOutput],
}

/// One job and where it stands.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    pub target: RunTarget,
    /// `<plugin id>/<analyzer>`.
    pub function: String,
    pub plugin_id: String,
    pub analyzer: String,
    /// The installed analyzer's name, else the one its run or task kept.
    pub name: String,
    pub state: JobState,
    /// The analyzer belongs to an installed package.
    pub installed: bool,
    /// Why the installed analyzer cannot be scheduled.
    pub unavailable: Option<String>,
    /// The job's published run.
    pub run: Option<JobRun>,
    /// The record types of the published run with their counts; without a
    /// published run, the types the analyzer declares, without counts.
    pub record_types: Vec<JobRecordType>,
    /// The job's latest task.
    pub task: Option<JobTask>,
}

/// The published run of a job.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRun {
    pub run_id: String,
    pub plugin_version: String,
    pub published_at: String,
    /// Records of the record types it declared (profile facts excluded).
    pub record_count: u64,
    pub warning_count: u64,
    pub synthetic_bytes: u64,
    /// An upstream run it read has been replaced since.
    pub stale: bool,
}

/// A record type a job produced or would produce.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecordType {
    pub record_type: String,
    pub label: String,
    /// The records the published run holds; `None` without one.
    pub count: Option<u64>,
}

/// The latest task of a job.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobTask {
    pub id: i64,
    pub status: SchedTaskStatus,
    /// Percent done.
    pub progress: i64,
    pub error: Option<String>,
    pub updated_at: String,
}

/// What one job has: its latest task and its published run.
#[derive(Clone, Copy, Default)]
struct Job<'a> {
    task: Option<&'a SchedTaskRecord>,
    run: Option<&'a RunOutput>,
}

/// The jobs of one evidence item, by target — the evidence, the identified
/// targets in their order, then the targets only tasks and runs name — and
/// then by function.
pub fn job_statuses(input: &StatusInput<'_>) -> Vec<JobStatus> {
    let registry = FunctionRegistry::from_definitions(input.definitions);
    let targets = listed_targets(input);
    // Every target a task or run names is listed; the evidence comes first.
    let index_of = |id: &str| {
        targets
            .iter()
            .position(|target| target.id == id)
            .unwrap_or_default()
    };
    let mut jobs: BTreeMap<(usize, String), Job<'_>> = BTreeMap::new();
    for (index, target) in targets.iter().enumerate() {
        for function in registry
            .all()
            .iter()
            .filter(|function| !function.internal && applies(function, target))
        {
            jobs.entry((index, function.function.clone())).or_default();
        }
    }
    for task in input.tasks {
        let job = jobs
            .entry((index_of(task.params.target_key()), task.name.clone()))
            .or_default();
        if job.task.is_none_or(|latest| latest.id < task.id) {
            job.task = Some(task);
        }
    }
    for output in input.runs {
        let function = function_name(&output.run.plugin_id, &output.run.analyzer);
        jobs.entry((index_of(&output.run.target.id), function))
            .or_default()
            .run = Some(output);
    }
    jobs.into_iter()
        .filter_map(|((index, function), job)| {
            let target = targets.get(index)?;
            Some(job.status(&registry, input.definitions, target, function))
        })
        .collect()
}

impl Job<'_> {
    fn status(
        self,
        registry: &FunctionRegistry,
        definitions: &[PluginDefinition],
        target: &RunTarget,
        function: String,
    ) -> JobStatus {
        let installed = registry.get(&function);
        let unavailable = installed.and_then(|found| found.unavailable.clone());
        let state = match (self.task.map(|task| task.status), self.run) {
            (Some(SchedTaskStatus::Running), _) => JobState::Running,
            (
                Some(
                    SchedTaskStatus::Created
                    | SchedTaskStatus::Queued
                    | SchedTaskStatus::Pause
                    | SchedTaskStatus::Offline,
                ),
                _,
            ) => JobState::Queued,
            (_, Some(_)) => JobState::Published,
            (Some(SchedTaskStatus::Failed), None) => JobState::Failed,
            (Some(SchedTaskStatus::Cancel), None) => JobState::Cancelled,
            (Some(SchedTaskStatus::Success) | None, None) if unavailable.is_some() => {
                JobState::Unavailable
            }
            (Some(SchedTaskStatus::Success) | None, None) => JobState::NotRun,
        };
        let (plugin_id, analyzer) = match function.split_once('/') {
            Some((plugin_id, analyzer)) => (plugin_id.to_owned(), analyzer.to_owned()),
            None => (function.clone(), String::new()),
        };
        let name = installed
            .map(|found| found.display_name.clone())
            .or_else(|| self.run.map(|output| output.run.analyzer_name.clone()))
            .or_else(|| self.task.map(|task| task.display_name.clone()))
            .unwrap_or_else(|| analyzer.clone());
        let record_types = match (self.run, installed) {
            (Some(output), _) => output
                .record_types
                .iter()
                .map(|stored| JobRecordType {
                    record_type: stored.schema.record_type.clone(),
                    label: stored.schema.label.clone(),
                    count: Some(stored.record_count),
                })
                .collect(),
            (None, Some(found)) => found
                .emits
                .iter()
                .map(|record_type| JobRecordType {
                    record_type: record_type.clone(),
                    label: definitions
                        .iter()
                        .find(|definition| definition.id() == found.plugin_id)
                        .and_then(|definition| definition.manifest.record(record_type))
                        .map(|schema| schema.label.clone())
                        .unwrap_or_default(),
                    count: None,
                })
                .collect(),
            (None, None) => Vec::new(),
        };
        JobStatus {
            target: target.clone(),
            function,
            plugin_id,
            analyzer,
            name,
            state,
            installed: installed.is_some(),
            unavailable,
            run: self.run.map(|output| JobRun {
                run_id: output.run.run_id.clone(),
                plugin_version: output.run.plugin_version.clone(),
                published_at: output.run.published_at.clone(),
                record_count: output
                    .record_types
                    .iter()
                    .map(|stored| stored.record_count)
                    .sum(),
                warning_count: output.run.warning_count,
                synthetic_bytes: output.run.synthetic_bytes,
                stale: output.run.stale,
            }),
            record_types,
            task: self.task.map(|task| JobTask {
                id: task.id,
                status: task.status,
                progress: task.progress,
                error: task.info.error.clone(),
                updated_at: task.update_at.clone(),
            }),
        }
    }
}

/// The evidence, the identified targets, then the targets only tasks and
/// runs name: systems, the targets found in them, files.
fn listed_targets(input: &StatusInput<'_>) -> Vec<RunTarget> {
    let mut targets = vec![RunTarget {
        kind: EVIDENCE_TARGET.to_owned(),
        id: String::new(),
        label: input.evidence_label.to_owned(),
    }];
    if let KnownTargets::Detected(detected) = input.targets {
        for target in detected {
            push_new(
                &mut targets,
                RunTarget {
                    kind: target.kind.clone(),
                    id: target.id.clone(),
                    label: target.label.clone(),
                },
            );
        }
    }
    let mut recorded: Vec<RunTarget> = input
        .tasks
        .iter()
        .map(task_target)
        .chain(input.runs.iter().map(|output| output.run.target.clone()))
        .collect();
    recorded.sort_by(|left, right| (rank(left), &left.id).cmp(&(rank(right), &right.id)));
    for target in recorded {
        push_new(&mut targets, target);
    }
    targets
}

/// Adds `target` unless a target of its id is listed.
fn push_new(targets: &mut Vec<RunTarget>, target: RunTarget) {
    if !targets.iter().any(|known| known.id == target.id) {
        targets.push(target);
    }
}

/// The order of a target only tasks and runs name.
fn rank(target: &RunTarget) -> u8 {
    match target.kind.as_str() {
        FILE_TARGET => 2,
        kind if kind
            .split_once('.')
            .is_some_and(|(namespace, _)| namespace == SYSTEM_NAMESPACE) =>
        {
            0
        }
        _ => 1,
    }
}

/// The target a task names.
fn task_target(task: &SchedTaskRecord) -> RunTarget {
    let params = &task.params;
    let id = params.target_key().to_owned();
    let kind = if params.system_id.is_some() {
        kind_of_id(&id).unwrap_or_default()
    } else if params.node_id.is_some() {
        FILE_TARGET.to_owned()
    } else {
        EVIDENCE_TARGET.to_owned()
    };
    let label = params
        .target_label
        .clone()
        .or_else(|| params.file_name.clone())
        .unwrap_or_else(|| id.clone());
    RunTarget { kind, id, label }
}

/// Whether task creation runs `function` on `target`: evidence analyzers on
/// the evidence, target analyzers on the targets of their kind.
fn applies(function: &SchedFunction, target: &RunTarget) -> bool {
    match function.scope {
        AnalyzerScope::Evidence => target.id.is_empty(),
        AnalyzerScope::Target => {
            !target.id.is_empty() && target.kind != FILE_TARGET && function.applies_to(&target.kind)
        }
        AnalyzerScope::Files => false,
    }
}

/// Why `analyze run --missing` leaves an analyzer out of its batch.
#[derive(Clone, Debug, PartialEq)]
pub enum Skipped {
    /// Its job on the target has this published run.
    Published { run_id: String },
    /// It cannot be scheduled, for this reason.
    Unavailable { reason: String },
}

/// The analyzers of a batch split by whether their job on the target has
/// results.
#[derive(Clone, Debug, PartialEq)]
pub struct Gaps<'a> {
    /// No published run: these are run.
    pub missing: Vec<&'a SchedFunction>,
    /// Left out, and why.
    pub skipped: Vec<(&'a SchedFunction, Skipped)>,
}

/// The analyzers of `functions`, a batch on the target `params` names, whose
/// job there has no published run in `runs`; the others, and those that
/// cannot be scheduled, are left out.
pub fn gaps<'a>(
    functions: &'a [SchedFunction],
    params: &TaskParams,
    runs: &[PublishedRun],
) -> Gaps<'a> {
    let mut found = Gaps {
        missing: Vec::new(),
        skipped: Vec::new(),
    };
    for function in functions {
        // The target key task creation gives the job of this scope.
        let key = match function.scope {
            AnalyzerScope::Target => params.system_id.as_deref(),
            AnalyzerScope::Files => params.node_id.as_deref(),
            AnalyzerScope::Evidence => None,
        }
        .unwrap_or_default();
        let job = job_key(&function.function, key);
        if let Some(run) = runs.iter().find(|run| run.job_key == job) {
            found.skipped.push((
                function,
                Skipped::Published {
                    run_id: run.run_id.clone(),
                },
            ));
        } else if let Some(reason) = &function.unavailable {
            found.skipped.push((
                function,
                Skipped::Unavailable {
                    reason: reason.clone(),
                },
            ));
        } else {
            found.missing.push(function);
        }
    }
    found
}

#[cfg(test)]
mod tests;
