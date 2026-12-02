//! `analyze status`: where every analyzer stands on every target of the
//! case's evidence ([`job_status`]), with the record types and counts each
//! published run holds. Like `results`, a one-shot run reads only the case's
//! files — `case.db` for the tasks, each evidence item's `records.db` for
//! the runs — and so knows only the targets those name. A process that
//! holds the evidence adds the targets it already identified, and
//! `--detect` identifies them first.
//!
//! Also here: the analysis overview of `case status`, and the analyzers
//! `analyze run --missing` leaves out.

use std::{collections::HashMap, path::Path};

use clap::{Args, ValueEnum};
use lovelycarve_plugin::descriptor::FILE_TARGET;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::super::results::source::ResultSource;
use crate::{
    cli::{exec::Exec, render, workspace::Evidence, CliError, Output},
    core::{
        analysis::results::record_query,
        casework::case_paths,
        common::ids::ImageId,
        extensions::{
            plugin::{cached_evidence_targets, PluginDefinition},
            task_scheduler::{
                job_status::{self, JobState, JobStatus, KnownTargets, Skipped, StatusInput},
                LocatedTarget, TaskFilter, TaskParams, TaskStore,
            },
        },
    },
};

#[derive(Args, Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusArgs {
    /// Limit results to this evidence item. The default includes all evidence in the case.
    #[arg(help = "只看这份检材；默认列出案件的全部检材")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
    /// Limit results to this target ID, such as `linux@part:2`. An empty string selects the whole evidence item.
    #[arg(help = "只看这个目标（target.id，如 linux@part:2；整个检材为空串）")]
    #[arg(long, value_name = "目标ID")]
    pub target: Option<String>,
    /// Show only this plugin's analyzers.
    #[arg(help = "只看这个插件的分析器")]
    #[arg(long, value_name = "插件ID")]
    pub plugin: Option<String>,
    /// Filter by these states. Repeat the option or pass comma-separated states.
    #[arg(help = "只看这些状态（可重复，或用逗号分隔）")]
    #[arg(long = "state", value_enum, value_delimiter = ',', value_name = "状态")]
    #[serde(default)]
    pub states: Vec<StateFilter>,
    /// Detect systems and detector targets on open evidence first, then list analyzers that have not run on any of those targets.
    #[arg(
        help = "先识别检材上的系统与探测器找到的目标（要打开检材），在全部目标上列出未运行的分析器"
    )]
    #[arg(long)]
    #[serde(default)]
    pub detect: bool,
}

/// A state `--state` asks for ([`JobState`]).
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StateFilter {
    /// Published results exist.
    #[value(help = "有已发布的结果")]
    Published,
    /// The latest task is running.
    #[value(help = "最近的任务在运行")]
    Running,
    /// The latest task is queued.
    #[value(help = "最近的任务在等待运行")]
    Queued,
    /// The latest task failed and there are no results.
    #[value(help = "最近的任务失败，没有结果")]
    Failed,
    /// The latest task was cancelled and there are no results.
    #[value(help = "最近的任务已取消，没有结果")]
    Cancelled,
    /// No task or results exist.
    #[value(help = "没有任务，也没有结果")]
    #[value(name = "notRun")]
    NotRun,
    /// No results exist and the analyzer cannot be scheduled.
    #[value(help = "没有结果，分析器不能调度")]
    Unavailable,
}

impl StateFilter {
    fn state(self) -> JobState {
        match self {
            Self::Published => JobState::Published,
            Self::Running => JobState::Running,
            Self::Queued => JobState::Queued,
            Self::Failed => JobState::Failed,
            Self::Cancelled => JobState::Cancelled,
            Self::NotRun => JobState::NotRun,
            Self::Unavailable => JobState::Unavailable,
        }
    }
}

/// Identified targets by evidence item.
type Detected = HashMap<ImageId, Vec<LocatedTarget>>;

/// A one-shot `analyze status` on the case in `case_dir`: no case backend,
/// no case process lock, no evidence.
pub fn read_only(case_dir: &Path, args: &StatusArgs) -> Result<Output, CliError> {
    list(&ResultSource::of_case(case_dir)?, args, &Detected::new())
}

/// `analyze status` where the evidence is held: with the targets this
/// process identified, or identifies now under `--detect`.
pub async fn run(exec: &Exec, args: StatusArgs) -> Result<Output, CliError> {
    let source = ResultSource::of_exec(exec).await?;
    let definitions = source.packages();
    let mut detected = Detected::new();
    for (alias, image_id) in scope(&source, &args)? {
        let targets = if args.detect {
            let evidence = exec.resolve(&alias).await?;
            // Sessions without their source bytes start no identification.
            if evidence.index_only {
                None
            } else {
                let entries = crate::commands::extensions::task_scheduler::sched_targets_list(
                    exec.state(),
                    image_id.clone(),
                )
                .await
                .map_err(super::operation("sched_targets_list"))?;
                Some(entries.into_iter().map(LocatedTarget::from).collect())
            }
        } else {
            cached_evidence_targets(&exec.state.targets, &image_id, &definitions).map(|found| {
                found
                    .entries()
                    .into_iter()
                    .map(LocatedTarget::from)
                    .collect()
            })
        };
        if let Some(targets) = targets {
            detected.insert(image_id, targets);
        }
    }
    tokio::task::spawn_blocking(move || list(&source, &args, &detected))
        .await
        .map_err(crate::cli::internal_error)?
}

/// The evidence `--evidence` names, else all of the case's.
fn scope(source: &ResultSource, args: &StatusArgs) -> Result<Vec<(String, ImageId)>, CliError> {
    Ok(match &args.evidence {
        Some(alias) => vec![source.resolve(Some(alias))?],
        None => source.evidence.clone(),
    })
}

fn list(source: &ResultSource, args: &StatusArgs, detected: &Detected) -> Result<Output, CliError> {
    let definitions = source.packages();
    let store = TaskStore::open(&case_paths::ledger_path(&source.case_dir))?;
    let wanted: Vec<JobState> = args.states.iter().map(|filter| filter.state()).collect();
    let mut items = Vec::new();
    let mut summary: HashMap<JobState, usize> = HashMap::new();
    let mut evidence_rows = Vec::new();
    for (alias, image_id) in scope(source, args)? {
        let targets = detected
            .get(&image_id)
            .map_or(KnownTargets::Recorded, |found| {
                KnownTargets::Detected(found)
            });
        evidence_rows.push(json!({"alias": alias, "targets": targets.as_str()}));
        for status in statuses(source, &store, &definitions, &alias, &image_id, targets)? {
            let shown = args
                .target
                .as_deref()
                .is_none_or(|target| status.target.id == target)
                && args
                    .plugin
                    .as_deref()
                    .is_none_or(|plugin| status.plugin_id == plugin)
                && (wanted.is_empty() || wanted.contains(&status.state));
            if shown {
                *summary.entry(status.state).or_default() += 1;
                items.push(item(&alias, &status));
            }
        }
    }
    let summary: Map<String, Value> = JobState::ALL
        .into_iter()
        .map(|state| {
            (
                state.as_str().to_owned(),
                json!(summary.get(&state).copied().unwrap_or_default()),
            )
        })
        .collect();
    Ok(Output::json(json!({
        "items": items,
        "evidence": evidence_rows,
        "summary": summary,
    })))
}

/// The jobs of one evidence item.
fn statuses(
    source: &ResultSource,
    store: &TaskStore,
    definitions: &[PluginDefinition],
    alias: &str,
    image_id: &ImageId,
    targets: KnownTargets<'_>,
) -> Result<Vec<JobStatus>, CliError> {
    let tasks = match store.evidence_id_for_image(image_id)? {
        Some(evidence_id) => store.list(&TaskFilter {
            evidence_id: Some(evidence_id),
            include_internal: true,
        })?,
        None => Vec::new(),
    };
    let runs = match source.records(image_id)? {
        Some(connection) => job_status::run_outputs(&connection)?,
        None => Vec::new(),
    };
    Ok(job_status::job_statuses(&StatusInput {
        definitions,
        evidence_label: alias,
        targets,
        tasks: &tasks,
        runs: &runs,
    }))
}

/// One job as `analyze status` lists it.
fn item(alias: &str, status: &JobStatus) -> Value {
    let mut target = json!({
        "kind": status.target.kind,
        "id": status.target.id,
        "label": status.target.label,
    });
    if status.target.kind == FILE_TARGET && !status.target.id.is_empty() {
        target["address"] = json!(format!("/{alias}/@{}", status.target.id));
    }
    let run = status.run.as_ref();
    json!({
        "evidence": alias,
        "target": target,
        "analyzer": status.function,
        "plugin": status.plugin_id,
        "name": status.name,
        "state": status.state,
        "installed": status.installed,
        "unavailable": status.unavailable,
        "runId": run.map(|run| &run.run_id),
        "pluginVersion": run.map(|run| &run.plugin_version),
        "publishedAt": run.map(|run| &run.published_at),
        "recordCount": run.map(|run| run.record_count),
        "warningCount": run.map(|run| run.warning_count),
        "syntheticBytes": run.map(|run| run.synthetic_bytes),
        "stale": run.map(|run| run.stale),
        "recordTypes": status.record_types,
        "task": status.task.as_ref().map(|task| json!({
            "id": format!("plugin:{}", task.id),
            "status": task.status,
            "progress": task.progress,
            "error": task.error,
            "updatedAt": task.updated_at,
        })),
    })
}

/// The analysis of each evidence item of the case in `case_dir`, for `case
/// status`: analyzers with published results and their records, and the
/// jobs running, waiting, failed or cancelled. Evidence without any is left
/// out.
pub async fn overview(
    exec: &Exec,
    case_dir: String,
    evidence: &[Evidence],
) -> Result<Vec<Value>, CliError> {
    let source = ResultSource::held(exec, case_dir, evidence);
    tokio::task::spawn_blocking(move || -> Result<Vec<Value>, CliError> {
        let definitions = source.packages();
        let store = TaskStore::open(&case_paths::ledger_path(&source.case_dir))?;
        let mut rows = Vec::new();
        for (alias, image_id) in &source.evidence {
            let statuses = statuses(
                &source,
                &store,
                &definitions,
                alias,
                image_id,
                KnownTargets::Recorded,
            )?;
            let runs: Vec<_> = statuses
                .iter()
                .filter_map(|status| status.run.as_ref())
                .collect();
            let count = |state: JobState| {
                statuses
                    .iter()
                    .filter(|status| status.state == state)
                    .count()
            };
            let row = json!({
                "evidence": alias,
                "published": runs.len(),
                "records": runs.iter().map(|run| run.record_count).sum::<u64>(),
                "running": count(JobState::Running),
                "queued": count(JobState::Queued),
                "failed": count(JobState::Failed),
                "cancelled": count(JobState::Cancelled),
            });
            let active = ["published", "running", "queued", "failed", "cancelled"]
                .iter()
                .any(|key| row[key].as_u64().is_some_and(|count| count > 0));
            if active {
                rows.push(row);
            }
        }
        Ok(rows)
    })
    .await
    .map_err(crate::cli::internal_error)?
}

/// What `analyze run --missing` runs and what it leaves out.
pub struct Missing {
    /// The analyzer ids to run.
    pub analyzers: Vec<String>,
    /// The analyzers left out, as `analyze run` reports them.
    pub skipped: Vec<Value>,
}

/// The analyzers of a batch of `plugin` on the target `params` names whose
/// job there has no published run yet; analyzers with results and those
/// that cannot be scheduled are left out.
pub async fn missing(
    exec: &Exec,
    plugin: &str,
    analyzers: &[String],
    image_id: &ImageId,
    params: TaskParams,
) -> Result<Missing, CliError> {
    let case_dir = exec.case_dir().await.ok_or_else(|| {
        CliError::new(
            "usage",
            "插件任务在案件里：用 -C <案件目录> 或 case open 打开案件",
        )
    })?;
    let scheduler = exec.state.scheduler.clone();
    let (plugin, analyzers, image_id) = (plugin.to_owned(), analyzers.to_vec(), image_id.clone());
    tokio::task::spawn_blocking(move || -> Result<Missing, CliError> {
        let functions = scheduler
            .batch_functions(&plugin, &analyzers, &image_id, &params)
            .map_err(|error| {
                super::operation("sched_task_batch_create")(crate::app::error::AppError::from(
                    error,
                ))
            })?;
        let runs = match record_query::open(Path::new(&case_dir), &image_id)? {
            Some(connection) => record_query::published_runs(&connection)?,
            None => Vec::new(),
        };
        let gaps = job_status::gaps(&functions, &params, &runs);
        Ok(Missing {
            analyzers: gaps
                .missing
                .iter()
                .map(|function| function.analyzer.clone())
                .collect(),
            skipped: gaps
                .skipped
                .iter()
                .map(|(function, why)| match why {
                    Skipped::Published { run_id } => json!({
                        "analyzer": function.function,
                        "reason": "published",
                        "runId": run_id,
                        "unavailable": null,
                    }),
                    Skipped::Unavailable { reason } => json!({
                        "analyzer": function.function,
                        "reason": "unavailable",
                        "runId": null,
                        "unavailable": reason,
                    }),
                })
                .collect(),
        })
    })
    .await
    .map_err(crate::cli::internal_error)?
}

fn label(state: JobState) -> &'static str {
    match state {
        JobState::Published => "已发布",
        JobState::Running => "运行中",
        JobState::Queued => "等待中",
        JobState::Failed => "失败",
        JobState::Cancelled => "已取消",
        JobState::NotRun => "未运行",
        JobState::Unavailable => "不可用",
    }
}

/// A job's state as text: running with its progress; published with what
/// a later task or an upstream change did to it.
fn state_text(item: &Value) -> String {
    let Some(state) = JobState::ALL
        .into_iter()
        .find(|state| item["state"] == state.as_str())
    else {
        return render::cell(&item["state"]);
    };
    match state {
        JobState::Running => match item["task"]["progress"].as_i64() {
            Some(progress) => format!("{} {progress}%", label(state)),
            None => label(state).to_owned(),
        },
        JobState::Published => {
            let mut notes = Vec::new();
            match item["task"]["status"].as_str() {
                Some("failed") => notes.push("重跑失败"),
                Some("cancel") => notes.push("重跑已取消"),
                _ => {}
            }
            if item["stale"] == Value::Bool(true) {
                notes.push("依赖已更新");
            }
            if notes.is_empty() {
                label(state).to_owned()
            } else {
                format!("{}（{}）", label(state), notes.join("，"))
            }
        }
        JobState::Queued
        | JobState::Failed
        | JobState::Cancelled
        | JobState::NotRun
        | JobState::Unavailable => label(state).to_owned(),
    }
}

/// `analyze status` as text: a row per job, the counts by state, and the
/// evidence whose targets are only those its tasks and runs name.
pub fn render(value: &Value) -> String {
    let items = value["items"].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = String::new();
    if items.is_empty() {
        out.push_str("（没有分析器或分析结果）\n");
    } else {
        let rows: Vec<Value> = items
            .iter()
            .map(|item| {
                let target = if item["target"]["id"] == "" {
                    json!("整个检材")
                } else {
                    item["target"]["label"].clone()
                };
                let output: Vec<String> = item["recordTypes"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .map(|record_type| match record_type["count"].as_u64() {
                        Some(count) => {
                            format!("{} {count}", render::cell(&record_type["recordType"]))
                        }
                        None => render::cell(&record_type["recordType"]),
                    })
                    .collect();
                json!({
                    "evidence": item["evidence"],
                    "target": target,
                    "analyzer": item["analyzer"],
                    "state": state_text(item),
                    "count": item["recordCount"],
                    "warnings": item["warningCount"],
                    "output": output.join(", "),
                })
            })
            .collect();
        let mut columns = vec![
            ("检材", "evidence"),
            ("目标", "target"),
            ("分析器", "analyzer"),
            ("状态", "state"),
            ("条数", "count"),
        ];
        // Only runs that kept warnings need the column.
        if items
            .iter()
            .any(|item| item["warningCount"].as_u64().is_some_and(|count| count > 0))
        {
            columns.push(("告警", "warnings"));
        }
        columns.push(("产出", "output"));
        out.push_str(&render::table(&rows, &columns));
    }
    let counts: Vec<String> = JobState::ALL
        .into_iter()
        .filter_map(|state| {
            let count = value["summary"][state.as_str()]
                .as_u64()
                .unwrap_or_default();
            (count > 0).then(|| format!("{} {count}", label(state)))
        })
        .collect();
    if !counts.is_empty() {
        out.push_str(&format!("{}\n", counts.join("，")));
    }
    let recorded: Vec<String> = value["evidence"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter(|evidence| evidence["targets"] == "recorded")
        .map(|evidence| render::cell(&evidence["alias"]))
        .collect();
    if !recorded.is_empty() {
        out.push_str(&format!(
            "（{} 只列出已有任务或运行的目标；加 --detect 识别检材上的全部目标）\n",
            recorded.join("、")
        ));
    }
    out
}

#[cfg(test)]
mod tests;
