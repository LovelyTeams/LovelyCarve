//! `analyze`: the analyzers of the installed plugins, the targets detected
//! on the evidence, where each analyzer stands on each target
//! ([`status`]), and runs — one batch of tasks for a plugin's analyzers on
//! one target, optionally waited for. Results are read with `results`
//! ([`super::results`]).
pub(super) mod status;

use std::{path::Path, time::Duration};

use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::Command;
use crate::{
    cli::{
        browsing::LastLink,
        exec::Exec,
        render,
        types::{
            options_object, parse_address, parse_host_path, parse_json_text, Address, HostPath,
        },
        CliError, Output,
    },
    core::{
        analysis::results::record_query,
        common::ids::NodeId,
        extensions::{
            plugin::AnalyzerScope,
            task_scheduler::{SchedBatch, SchedTaskRecord, SchedTaskStatus, TaskParams},
        },
    },
};
use lovelycarve_plugin::descriptor::EVIDENCE_TARGET;

/// How often a waited batch is looked at.
const WAIT_POLL: Duration = Duration::from_millis(100);

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeArgs {
    #[command(subcommand)]
    pub command: AnalyzeCommand,
}

#[derive(Subcommand, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AnalyzeCommand {
    /// List analyzers, their target types and emitted records, and the analyzers available for each evidence target. Targets include the entire evidence item, detected systems, and detector matches.
    #[command(
        about = "列出分析器（目标与产出的记录类型），以及检材上的目标（整个检材、识别出的系统、探测器找到的目标）和各目标上可运行的分析器"
    )]
    Ls(EvidenceOption),
    /// Show each analyzer's status on each target: published with counts by record type, running, queued, failed, cancelled, not yet run, or unavailable. Without `--detect`, read case files without taking the case lock.
    #[command(
        about = "每个分析器在每个目标上的状态：已发布（及各记录类型的条数）、运行中、等待中、失败、已取消、未运行或不可用；不加 --detect 时只读案件文件，不占用案件"
    )]
    Status(status::StatusArgs),
    /// Create tasks for all or selected analyzers from one plugin on a single target.
    #[command(about = "为一个插件在一个目标上的全部或部分分析器建一批任务")]
    Run(RunArgs),
    /// Run one analyzer from a plugin directory with plugin.json, or a declarative package with package.toml, in a temporary case. List records without creating tasks or keeping results.
    #[command(
        about = "在临时案件里运行插件包目录（带 plugin.json 的插件包，或带 package.toml 的声明式插件包）的一个分析器并列出记录；不建任务，不留结果"
    )]
    Try(TryArgs),
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TryArgs {
    /// Plugin package directory.
    #[arg(help = "插件包目录")]
    #[arg(value_parser = parse_host_path, value_name = "插件包目录")]
    pub package: HostPath,
    /// Analyzer ID.
    #[arg(help = "分析器 ID")]
    #[arg(value_name = "分析器")]
    pub analyzer: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
    /// Target ID from `analyze ls`. Defaults to the first target the analyzer supports.
    #[arg(help = "目标 ID（analyze ls 列出）；省略时取分析器适用的第一个目标")]
    #[arg(long, value_name = "目标ID")]
    pub target: Option<String>,
}

#[derive(Args, Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceOption {
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunArgs {
    /// Plugin or `plugin/analyzer[,analyzer…]`. Use the function names from `analyze ls`, for example `org.lovelycarve.linuxinfo/users,groups`. A plugin by itself selects all its analyzers that apply to the target.
    #[arg(
        help = "插件，或 插件/分析器[,分析器…]（analyze ls 的 function，如 org.lovelycarve.linuxinfo/users,groups）；只写插件时运行它适用于目标的全部分析器"
    )]
    #[arg(value_name = "插件[/分析器,…]")]
    pub analyzers: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
    /// Target ID from `analyze ls`, such as `linux@part:2` for a system or `app.chrome@part:3/Users/alice/…` for a detector target. Omitting both this option and `--file` selects the entire evidence item.
    #[arg(
        help = "目标（analyze ls 返回的目标 ID：系统如 linux@part:2，探测器找到的目标如 app.chrome@part:3/Users/alice/…）；与 --file 都省略时为整个检材"
    )]
    #[arg(long, value_name = "目标ID", conflicts_with = "file")]
    pub target: Option<String>,
    /// Input file for a file-level analyzer.
    #[arg(help = "文件级分析器的目标文件")]
    #[arg(long, value_parser = parse_address, value_name = "路径")]
    pub file: Option<Address>,
    /// Repeatable analyzer option in `key=value` form. Preserve the type of JSON values and pass each option only to analyzers that declare it.
    #[arg(help = "分析器选项 键=值（可重复）；值是 JSON 时保持类型；只交给声明了它的分析器")]
    #[arg(long = "option", value_name = "键=值")]
    pub options: Vec<String>,
    /// Analyzer options as a JSON object supplied directly or through `@file`. Merge it with `--option`.
    #[arg(help = "分析器选项的 JSON 对象（文本或 @文件）；与 --option 合并")]
    #[arg(long, value_name = "JSON")]
    pub options_json: Option<String>,
    /// Wait for the batch to finish and return each task's status, run ID, and counts per record type.
    #[arg(help = "等待这批任务结束，返回每个任务的状态、运行 ID 和各记录类型的条数")]
    #[arg(long)]
    #[serde(default)]
    pub wait: bool,
    /// Schedule only analyzers without published results on this target. List analyzers with results and unavailable analyzers under `skipped`.
    #[arg(
        help = "只为在该目标上还没有已发布结果的分析器建任务；已有结果或不可用的分析器跳过，列在 skipped 中"
    )]
    #[arg(long)]
    #[serde(default)]
    pub missing: bool,
}

pub fn analyze_path(args: &AnalyzeArgs) -> &'static str {
    match args.command {
        AnalyzeCommand::Ls(_) => "analyze ls",
        AnalyzeCommand::Status(_) => "analyze status",
        AnalyzeCommand::Run(_) => "analyze run",
        AnalyzeCommand::Try(_) => "analyze try",
    }
}

/// Whether `command` reads only the case's files in a one-shot run:
/// `analyze status` without `--detect`.
pub fn reads_only(command: &Command) -> bool {
    matches!(
        command,
        Command::Analyze(AnalyzeArgs {
            command: AnalyzeCommand::Status(status),
        }) if !status.detect
    )
}

/// Runs an `analyze` command [`reads_only`] accepts straight on the case in
/// `case_dir`.
pub fn read_only(case_dir: &Path, args: &AnalyzeArgs) -> Result<Output, CliError> {
    match &args.command {
        AnalyzeCommand::Status(status) => status::read_only(case_dir, status),
        AnalyzeCommand::Ls(_) | AnalyzeCommand::Run(_) | AnalyzeCommand::Try(_) => Err(
            CliError::new("usage", "只有 analyze status 能直接读取案件文件"),
        ),
    }
}

fn operation(name: &'static str) -> impl Fn(crate::app::error::AppError) -> CliError {
    move |error| crate::cli::command_error(error).in_operation(name)
}

pub async fn analyze(exec: &Exec, args: AnalyzeArgs) -> Result<Output, CliError> {
    use crate::commands::extensions::task_scheduler as scheduler;
    match args.command {
        AnalyzeCommand::Ls(option) => {
            let functions = scheduler::sched_task_functions(exec.state())
                .await
                .map_err(operation("sched_task_functions"))?;
            let evidence = match option.evidence.as_deref() {
                Some(alias) => Some(exec.resolve(alias.trim_start_matches('/')).await?),
                None => exec.resolve_default(None).await.ok(),
            };
            let mut value = json!({});
            if let Some(evidence) = evidence {
                let targets = scheduler::sched_targets_list(exec.state(), evidence.image_id)
                    .await
                    .map_err(operation("sched_targets_list"))?;
                // What runs on each target: the evidence first, then every
                // identified system and found target.
                let runs_on = |scope: AnalyzerScope, kind: &str| -> Vec<&str> {
                    functions
                        .iter()
                        .filter(|function| {
                            !function.internal
                                && function.scope == scope
                                && (scope != AnalyzerScope::Target || function.applies_to(kind))
                        })
                        .map(|function| function.function.as_str())
                        .collect()
                };
                let mut listed = vec![json!({
                    "kind": EVIDENCE_TARGET,
                    "id": "",
                    "label": evidence.alias,
                    "parent": null,
                    "root": "",
                    "analyzers": runs_on(AnalyzerScope::Evidence, EVIDENCE_TARGET),
                })];
                for target in &targets {
                    let mut entry = serde_json::to_value(target)?;
                    entry["analyzers"] = json!(runs_on(AnalyzerScope::Target, &target.kind));
                    listed.push(entry);
                }
                value["evidence"] = json!(evidence.alias);
                value["targets"] = Value::Array(listed);
            }
            value["functions"] = serde_json::to_value(crate::cli::wire::Camel(functions))?;
            Ok(Output::json(value))
        }
        AnalyzeCommand::Status(args) => status::run(exec, args).await,
        AnalyzeCommand::Run(run) => {
            let (plugin, mut analyzers) = match run.analyzers.split_once('/') {
                Some((plugin, list)) => (
                    plugin.to_owned(),
                    list.split(',')
                        .map(str::trim)
                        .filter(|analyzer| !analyzer.is_empty())
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                ),
                None => (run.analyzers.clone(), Vec::new()),
            };
            let (evidence, node_id, file_name) = match &run.file {
                Some(address) => {
                    let target = exec.target(address, LastLink::Follow).await?;
                    let name = target.name().to_owned();
                    let node = NodeId::from(target.node_id());
                    (target.evidence, Some(node), Some(name))
                }
                None => (
                    exec.resolve_default(run.evidence.as_deref()).await?,
                    None,
                    None,
                ),
            };
            let mut options = match run.options_json.as_deref() {
                Some(text) => match parse_json_text(text)? {
                    Value::Object(object) => object,
                    _ => return Err(CliError::new("usage", "--options-json 必须是 JSON 对象")),
                },
                None => serde_json::Map::new(),
            };
            options.extend(options_object(&run.options)?);
            // `--missing`: only the analyzers without results on the target.
            let skipped = if run.missing {
                let params = TaskParams {
                    node_id: node_id.clone().map(String::from),
                    file_name: file_name.clone(),
                    system_id: run.target.clone(),
                    ..TaskParams::default()
                };
                let found =
                    status::missing(exec, &plugin, &analyzers, &evidence.image_id, params).await?;
                if found.analyzers.is_empty() {
                    return Ok(Output::json(json!({
                        "batchId": null,
                        "created": 0,
                        "tasks": [],
                        "skipped": found.skipped,
                    })));
                }
                analyzers = found.analyzers;
                Some(found.skipped)
            } else {
                None
            };
            let with_skipped = |mut value: Value| {
                if let Some(skipped) = &skipped {
                    value["skipped"] = json!(skipped);
                }
                value
            };
            let batch = scheduler::sched_task_batch_create(
                exec.state(),
                plugin,
                Some(analyzers),
                evidence.image_id.clone(),
                node_id,
                file_name,
                run.target,
                (!options.is_empty()).then_some(Value::Object(options)),
            )
            .await
            .map_err(operation("sched_task_batch_create"))?;
            if !run.wait {
                return Ok(Output::json(with_skipped(batch_value(&batch, None))));
            }
            let finished = wait_for(exec, &batch).await?;
            let case_dir = exec.case_dir().await;
            let connection = match &case_dir {
                Some(dir) => record_query::open(std::path::Path::new(dir), &evidence.image_id)?,
                None => None,
            };
            let mut counts = Vec::new();
            for task in &finished {
                let audit = match (
                    &connection,
                    task.result
                        .as_ref()
                        .and_then(|result| result.run_id.as_deref()),
                ) {
                    (Some(connection), Some(run_id)) => {
                        record_query::run_audit(connection, run_id)?
                    }
                    _ => None,
                };
                counts.push(audit.map(|audit| {
                    audit
                        .record_types
                        .iter()
                        .map(|record_type| {
                            (record_type.record_type.clone(), json!(record_type.count))
                        })
                        .collect::<serde_json::Map<String, Value>>()
                }));
            }
            let finished_batch = SchedBatch {
                tasks: finished,
                ..batch
            };
            let value = with_skipped(batch_value(&finished_batch, Some(&counts)));
            let failed: Vec<String> = finished_batch
                .tasks
                .iter()
                .filter(|task| task.status != SchedTaskStatus::Success)
                .map(|task| {
                    format!(
                        "- {}（plugin:{}）：{}{}",
                        task.name,
                        task.id,
                        task.status.as_str(),
                        task.info
                            .error
                            .as_deref()
                            .map(|error| format!("，{error}"))
                            .unwrap_or_default()
                    )
                })
                .collect();
            if failed.is_empty() {
                return Ok(Output::json(value));
            }
            let mut error = CliError::new(
                "tasksFailed",
                format!(
                    "这批任务中 {} 个没有成功，其余照常发布：\n{}",
                    failed.len(),
                    failed.join("\n")
                ),
            );
            error.details = Some(value);
            Err(error)
        }
        AnalyzeCommand::Try(args) => try_package(exec, args).await,
    }
}

/// `analyze try`: the analyzer's records from a scratch case, addressed like
/// `results rows`.
async fn try_package(exec: &Exec, args: TryArgs) -> Result<Output, CliError> {
    use super::results::source::{address_file_values, address_sources, file_fields};

    let evidence = exec.resolve_default(args.evidence.as_deref()).await?;
    let outcome = crate::app::workflows::plugin_try::try_analyzer(
        &exec.state,
        &evidence.image_id,
        args.package.as_path(),
        &args.analyzer,
        args.target.as_deref(),
    )
    .await
    .map_err(|error| operation("analyze try")(crate::app::error::AppError::from(error)))?;
    let mut records = Vec::new();
    for page in &outcome.pages {
        let files = file_fields(&page.columns);
        let mut value = serde_json::to_value(page)?;
        if let Some(items) = value["items"].as_array_mut() {
            for item in items {
                address_sources(&mut item["sources"], &evidence.alias);
                address_file_values(&mut item["values"], &files, &evidence.alias);
            }
        }
        if let Some(object) = value.as_object_mut() {
            object.remove("runs");
            object.remove("nextCursor");
        }
        records.push(value);
    }
    let audit = outcome.audit.as_ref();
    Ok(Output::json(json!({
        "plugin": outcome.plugin_id,
        "analyzer": outcome.analyzer,
        "evidence": evidence.alias,
        "target": outcome.target,
        "summary": outcome.summary,
        "warningCount": audit.map_or(0, |audit| audit.warning_count),
        "warnings": audit.map_or(json!([]), |audit| json!(audit.warnings)),
        "syntheticBytes": audit.map_or(0, |audit| audit.synthetic_bytes),
        "inputCount": audit.map_or(0, |audit| audit.input_count),
        "records": records,
        "truncated": outcome.truncated,
    })))
}

/// Waits until every task of `batch` ended; returns them as they ended.
async fn wait_for(exec: &Exec, batch: &SchedBatch) -> Result<Vec<SchedTaskRecord>, CliError> {
    loop {
        let mut current = Vec::with_capacity(batch.tasks.len());
        for task in &batch.tasks {
            current.push(
                exec.state
                    .scheduler
                    .get(task.id)
                    .map_err(|error| CliError::from(crate::app::error::AppError::from(error)))?,
            );
        }
        if current.iter().all(|task| task.status.is_terminal()) {
            return Ok(current);
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
}

/// A batch as `analyze run` reports it; `counts` (after `--wait`) holds
/// each task's records by record type.
fn batch_value(
    batch: &SchedBatch,
    counts: Option<&[Option<serde_json::Map<String, Value>>]>,
) -> Value {
    let tasks: Vec<Value> = batch
        .tasks
        .iter()
        .enumerate()
        .map(|(index, task)| {
            let result = task.result.as_ref();
            let mut item = json!({
                "id": format!("plugin:{}", task.id),
                "analyzer": task.name,
                "target": task.params.target_label,
                "status": task.status,
                "batch": task.params.batch,
                "runId": result.and_then(|result| result.run_id.clone()),
                "recordCount": result.map(|result| result.record_count),
                "warningCount": result.map(|result| result.warning_count),
                "syntheticBytes": result.map(|result| result.synthetic_bytes),
                "error": task.info.error,
            });
            if let Some(counts) = counts {
                item["recordTypes"] = counts
                    .get(index)
                    .cloned()
                    .flatten()
                    .map_or(Value::Null, Value::Object);
            }
            item
        })
        .collect();
    json!({
        "batchId": batch.batch_id,
        "created": batch.created,
        "tasks": tasks,
    })
}

pub fn render(command: &Command, value: &Value) -> Option<String> {
    match command {
        Command::Analyze(AnalyzeArgs {
            command: AnalyzeCommand::Ls(_),
        }) => {
            let rows: Vec<Value> = value["functions"]
                .as_array()
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(|function| {
                    let emits: Vec<String> = function["emits"]
                        .as_array()
                        .map_or(&[][..], Vec::as_slice)
                        .iter()
                        .map(render::cell)
                        .collect();
                    let reads: Vec<String> = function["reads"]
                        .as_array()
                        .map_or(&[][..], Vec::as_slice)
                        .iter()
                        .map(|read| render::cell(&read["source"]))
                        .collect();
                    json!({
                        "function": function["function"],
                        "target": function["target"],
                        "name": function["displayName"],
                        "emits": emits.join(" "),
                        "reads": reads.join(" "),
                        "unavailable": function["unavailable"],
                    })
                })
                .collect();
            let mut columns = vec![
                ("分析器", "function"),
                ("目标", "target"),
                ("名称", "name"),
                ("产出", "emits"),
            ];
            // Only a registry with reads or unschedulable analyzers needs the columns.
            if rows.iter().any(|row| row["reads"] != "") {
                columns.push(("读取", "reads"));
            }
            if rows.iter().any(|row| !row["unavailable"].is_null()) {
                columns.push(("不可用", "unavailable"));
            }
            let mut out = render::table(&rows, &columns);
            if let Some(targets) = value["targets"].as_array() {
                let rows: Vec<Value> = targets
                    .iter()
                    .map(|target| {
                        json!({
                            "id": target["id"],
                            "kind": target["kind"],
                            "label": target["label"],
                            "analyzers": target["analyzers"].as_array().map_or(0, Vec::len),
                        })
                    })
                    .collect();
                out.push('\n');
                out.push_str(&render::table(
                    &rows,
                    &[
                        ("目标", "id"),
                        ("类型", "kind"),
                        ("名称", "label"),
                        ("分析器", "analyzers"),
                    ],
                ));
            }
            Some(out)
        }
        Command::Analyze(AnalyzeArgs {
            command: AnalyzeCommand::Status(_),
        }) => Some(status::render(value)),
        Command::Analyze(AnalyzeArgs {
            command: AnalyzeCommand::Run(_),
        }) => {
            let mut out = render::table(
                value["tasks"].as_array().map_or(&[][..], Vec::as_slice),
                &[
                    ("任务", "id"),
                    ("分析器", "analyzer"),
                    ("目标", "target"),
                    ("状态", "status"),
                    ("运行", "runId"),
                    ("条数", "recordCount"),
                ],
            );
            // `--missing`: the analyzers left out, by why.
            let skipped = value["skipped"].as_array().map_or(&[][..], Vec::as_slice);
            for (reason, heading) in [("published", "已有结果"), ("unavailable", "不可用")] {
                let names: Vec<String> = skipped
                    .iter()
                    .filter(|item| item["reason"] == reason)
                    .map(|item| render::cell(&item["analyzer"]))
                    .collect();
                if !names.is_empty() {
                    out.push_str(&format!("{heading}，跳过：{}\n", names.join("、")));
                }
            }
            Some(out)
        }
        Command::Analyze(AnalyzeArgs {
            command: AnalyzeCommand::Try(_),
        }) => Some(render_try(value)),
        _ => None,
    }
}

/// `analyze try` as text: the run, then each record type as a table.
fn render_try(value: &Value) -> String {
    let target = value["target"]
        .as_str()
        .filter(|target| !target.is_empty())
        .unwrap_or("整个检材");
    let mut out = format!(
        "{}/{} @ {target}\n",
        render::cell(&value["plugin"]),
        render::cell(&value["analyzer"])
    );
    if let Some(summary) = value["summary"].as_str() {
        out.push_str(&format!("{summary}\n"));
    }
    for page in value["records"].as_array().map_or(&[][..], Vec::as_slice) {
        out.push_str(&format!(
            "\n== {}（{}）{} 条\n",
            render::cell(&page["label"]),
            render::cell(&page["recordType"]),
            render::cell(&page["total"])
        ));
        let shown: Vec<(String, String)> = page["columns"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|column| column["hidden"] != Value::Bool(true))
            .map(|column| (render::cell(&column["label"]), render::cell(&column["id"])))
            .collect();
        let rows: Vec<Value> = page["items"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|item| item["values"].clone())
            .collect();
        let headers: Vec<(&str, &str)> = shown
            .iter()
            .map(|(label, id)| (label.as_str(), id.as_str()))
            .collect();
        out.push_str(&render::table(&rows, &headers));
    }
    let warnings = value["warnings"].as_array().map_or(&[][..], Vec::as_slice);
    if !warnings.is_empty() {
        out.push_str(&format!(
            "\n告警 {} 条\n",
            render::cell(&value["warningCount"])
        ));
        for warning in warnings {
            let path = warning["path"].as_str();
            out.push_str(&format!(
                "- {}：{}{}\n",
                render::cell(&warning["code"]),
                path.map(|path| format!("{path}：")).unwrap_or_default(),
                render::cell(&warning["message"])
            ));
        }
    }
    if value["truncated"] == Value::Bool(true) {
        out.push_str(&format!(
            "（每种记录只列出前 {} 条）\n",
            crate::app::workflows::plugin_try::MAX_TRY_RECORDS
        ));
    }
    out
}
