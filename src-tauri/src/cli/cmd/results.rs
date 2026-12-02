//! `results`: published analysis records through the results read contract
//! ([`result_read`]) — by record type across the runs published now, page
//! by page with a cursor, or streamed into a new file — plus record
//! details, run audits, column facets, record type schemas and BCP imports.
//!
//! Every command but `import` reads only the case's `case.db` (evidence and
//! aliases) and the evidence's `records.db`. A one-shot process runs them
//! straight on those files ([`read_only`]): no case backend, no case process
//! lock, no evidence. Published runs never change, so results stay readable
//! while the desktop app or a case backend holds the case.

mod export;
pub(super) mod source;
#[cfg(test)]
mod tests;

use std::path::Path;

use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::Command;
use crate::{
    cli::{
        exec::Exec,
        render,
        types::{parse_host_path, HostPath},
        CliError, Output,
    },
    core::analysis::results::{
        analysis_query::{
            self, AnalysisColumnValuesQuery, AnalysisRecordsQuery, AnalysisTreeEvidence,
        },
        models::{AnalysisTreeNode, BcpRecordScope},
        record_query::{self, ColumnFilter, MAX_PAGE_LIMIT},
        result_read::{self, ReadScope, Resolved, RowsPage, RowsQuery},
    },
};
use source::{address_sources, ResultSource};

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultsArgs {
    #[command(subcommand)]
    pub command: Option<ResultsCommand>,
}

#[derive(Subcommand, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResultsCommand {
    /// List results. The default view shows one record type per target with record count, deleted count, run, warning count, and staleness.
    #[command(
        about = "列出结果（默认）：每行一个目标上的一种记录类型，带条数、已删除数、运行、告警数与是否过期"
    )]
    Ls(LsArgs),
    /// Read a record type by page from its published runs on the evidence. Filter by target, analyzer, or run.
    #[command(
        about = "分页读取一种记录：检材里产出它的全部已发布运行，可按目标、分析器或运行缩小"
    )]
    Rows(RowsArgs),
    /// Stream a record type to a new JSONL or CSV file.
    #[command(about = "把一种记录流式导出到新文件（JSONL 或 CSV）")]
    Export(ExportArgs),
    /// List distinct values from a record column and their counts.
    #[command(about = "列出记录列的去重值与出现次数")]
    Facets(FacetsArgs),
    /// Show one record in detail.
    #[command(about = "一条记录的详情")]
    Show(RecordArgs),
    /// Show the run audit: input, options, profile facts, warnings, and zero-filled source bytes.
    #[command(about = "一次运行的审计：输入、选项、画像事实、告警与补零的源字节")]
    Run(RunId),
    /// Show fields and field types for a record type.
    #[command(about = "一种记录类型的字段与类型")]
    Schema(SchemaArgs),
    /// Publish a BCP package opened as evidence, from a ZIP or directory, as analysis results.
    #[command(about = "把 BCP 数据包（作为检材打开的 ZIP 或目录）发布为分析结果")]
    Import(ImportArgs),
}

#[derive(Args, Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsArgs {
    /// List only this evidence item. Defaults to all evidence in the case.
    #[arg(help = "只列这份检材；默认列出案件的全部检材")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
    /// List only this target ID, such as `linux@part:2`. An empty string selects the whole evidence item.
    #[arg(help = "只列这个目标（target.id，如 linux@part:2；整个检材为空串）")]
    #[arg(long, value_name = "目标ID")]
    pub target: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeArgs {
    /// Record type from `results ls`, such as `linux.user`.
    #[arg(help = "记录类型（results ls 的 recordType，如 linux.user）")]
    #[arg(value_name = "记录类型")]
    pub record_type: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
    /// Read runs on this target only. Use the target ID from `results ls`, such as `linux@part:2`, or an empty string for the whole evidence item.
    #[arg(
        help = "只读这个目标上的运行（results ls 的 target.id，如 linux@part:2；整个检材为空串）"
    )]
    #[arg(long, value_name = "目标ID")]
    pub target: Option<String>,
    /// Read runs from this analyzer only, specified as plugin/analyzer or an analyzer ID.
    #[arg(help = "只读这个分析器的运行（插件/分析器，或分析器 ID）")]
    #[arg(long, value_name = "分析器")]
    pub analyzer: Option<String>,
    /// Pin these run IDs. Repeatable. Return sourceChanged if a pinned run has been replaced.
    #[arg(help = "固定读取这次运行（可重复）；它已被替换时以 sourceChanged 失败")]
    #[arg(long = "run", value_name = "运行ID")]
    pub runs: Vec<String>,
}

#[derive(Args, Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterArgs {
    /// Match a keyword in titles and text columns. Ignore ASCII case.
    #[arg(help = "关键词：匹配标题与文本类列（ASCII 不区分大小写）")]
    #[arg(long, value_name = "文本")]
    pub keyword: Option<String>,
    /// Repeatable column-value filter in `column-id=value` form. Combine values with OR within a column and AND across columns. An empty string matches empty cells.
    #[arg(help = "列值筛选（列id=值，可重复；同列或、跨列且；空串匹配空单元格）")]
    #[arg(long = "filter", value_name = "列=值")]
    pub filters: Vec<String>,
    /// Sort by a column ID or `title`. Defaults to record production order.
    #[arg(help = "排序列：列 id 或 title；默认按产出顺序")]
    #[arg(long, value_name = "列")]
    pub sort: Option<String>,
    /// Sort in descending order.
    #[arg(help = "降序")]
    #[arg(long)]
    pub desc: bool,
    /// Show only this value in the grouping field. An empty string selects records without a value.
    #[arg(help = "只看分组字段的这个子项（空串为无值的记录）")]
    #[arg(long, value_name = "值")]
    pub group: Option<String>,
    /// BCP source application codes to include. Repeatable.
    #[arg(help = "BCP：只看这些原始应用编码（可重复）")]
    #[arg(long = "bcp-app", value_name = "编码")]
    pub bcp_apps: Vec<String>,
    /// BCP account to include. An empty string selects records without an account.
    #[arg(help = "BCP：只看这个账号；空字符串表示无账号的记录")]
    #[arg(long, value_name = "账号")]
    pub bcp_account: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsArgs {
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[command(flatten)]
    #[serde(default)]
    pub filter: FilterArgs,
    /// Records per page (1–500).
    #[arg(help = "每页记录数（1–500）")]
    #[arg(long, default_value_t = 100)]
    pub limit: i64,
    /// Continue from the previous nextCursor. The cursor pins the runs it reads.
    #[arg(help = "从上一页的 nextCursor 继续；游标固定了它读的运行")]
    #[arg(long, value_name = "游标")]
    pub cursor: Option<String>,
    /// Read all pages.
    #[arg(help = "一次读完全部页")]
    #[arg(long, conflicts_with = "cursor")]
    #[serde(default)]
    pub all: bool,
    /// Read legacy plugin results when `results ls` reports `legacy: true`. Select the run with `--run`.
    #[arg(help = "读取旧版本插件的结果（results ls 中 legacy 为 true 时；用 --run 指定运行）")]
    #[arg(long)]
    #[serde(default)]
    pub legacy: bool,
    /// Rows to skip in legacy results (`--legacy`).
    #[arg(help = "旧版本结果跳过的记录数（--legacy）")]
    #[arg(long, default_value_t = 0, requires = "legacy")]
    #[serde(default)]
    pub offset: i64,
}

#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// JSON with one record per line.
    #[value(help = "每行一条记录的 JSON")]
    #[default]
    Jsonl,
    /// Tabular output with one field per column.
    #[value(help = "表格：每列一个字段")]
    Csv,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportArgs {
    #[command(flatten)]
    pub scope: ScopeArgs,
    #[command(flatten)]
    #[serde(default)]
    pub filter: FilterArgs,
    /// Output file, which must not exist yet. It appears only after a successful export.
    #[arg(help = "输出文件（必须不存在；导出成功后才出现）")]
    #[arg(short = 'o', long, value_parser = parse_host_path, value_name = "文件")]
    pub output: HostPath,
    /// Output format.
    #[arg(help = "格式")]
    #[arg(long, value_enum, default_value_t = ExportFormat::Jsonl)]
    #[serde(default)]
    pub format: ExportFormat,
    /// Save plugin-extracted media from blob fields in this new directory, one file per value.
    #[arg(help = "把插件解出的媒体（blob 字段）另存到这个新目录，每个值一个文件")]
    #[arg(long, value_parser = parse_host_path, value_name = "目录")]
    #[serde(default)]
    pub media: Option<HostPath>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FacetsArgs {
    /// Run ID from `results ls`.
    #[arg(help = "运行 ID（results ls 中的 runId）")]
    #[arg(value_name = "运行ID")]
    pub run_id: String,
    /// Record type from `results ls`, such as `chat.msg`.
    #[arg(help = "记录类型（results ls 中的 recordType，如 chat.msg）")]
    #[arg(value_name = "记录类型")]
    pub record_type: String,
    /// Column ID to count, from the field IDs in `results schema`.
    #[arg(help = "要统计的列 id（results schema 中的字段 id）")]
    #[arg(value_name = "列")]
    pub column: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
    /// Apply the same keyword filter as `results rows` before counting.
    #[arg(help = "关键词：与 results rows 同一口径，先过滤再统计")]
    #[arg(long, value_name = "文本")]
    pub keyword: Option<String>,
    /// Repeatable active filters in `column-id=value` form. Ignore this column's own filter when counting its values.
    #[arg(help = "已生效的列值筛选（列id=值，可重复；统计本列时自动排除自身条件）")]
    #[arg(long = "filter", value_name = "列=值")]
    pub filters: Vec<String>,
    /// Maximum number of distinct values to return (1–500, default 200).
    #[arg(help = "最多返回的去重值个数（1–500，默认 200）")]
    #[arg(long, default_value_t = 200)]
    pub limit: i64,
    /// Read legacy plugin results when `results ls` reports `legacy: true`.
    #[arg(help = "读取旧版本插件的结果（results ls 中 legacy 为 true 时）")]
    #[arg(long)]
    pub legacy: bool,
    /// BCP source application codes to include. Repeatable.
    #[arg(help = "BCP：只看这些原始应用编码（可重复）")]
    #[arg(long = "bcp-app", value_name = "编码")]
    pub bcp_apps: Vec<String>,
    /// BCP account to include. An empty string selects records without an account.
    #[arg(help = "BCP：只看这个账号；空字符串表示无账号的记录")]
    #[arg(long, value_name = "账号")]
    pub bcp_account: Option<String>,
    /// Count only this value in the grouping field, using the same filter as `results rows --group`.
    #[arg(help = "只统计分组字段的这个子项（与 results rows --group 同一口径）")]
    #[arg(long, value_name = "值")]
    pub group: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordArgs {
    /// Record ID returned by `results rows`.
    #[arg(help = "记录 ID（results rows 返回的 recordId）")]
    #[arg(value_name = "记录ID")]
    pub record_id: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunId {
    /// Run ID.
    #[arg(help = "运行 ID")]
    #[arg(value_name = "运行ID")]
    pub run_id: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaArgs {
    /// Record type, for example `linux.user`.
    #[arg(help = "记录类型（如 linux.user）")]
    #[arg(value_name = "记录类型")]
    pub record_type: String,
    /// Evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "检材别名；只有一份检材时可省略")]
    #[arg(long, value_name = "别名")]
    pub evidence: Option<String>,
}

#[derive(Args, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportArgs {
    /// BCP evidence alias. Omit it if there is only one evidence item.
    #[arg(help = "BCP 检材的别名；只有一份检材时可省略")]
    #[arg(value_name = "别名")]
    pub evidence: Option<String>,
    /// Re-read the source and replace the previous import after a successful run.
    #[arg(help = "重新读取源件，成功后替换上一次导入的结果")]
    #[arg(long)]
    pub replace: bool,
}

pub fn path(args: &ResultsArgs) -> &'static str {
    match &args.command {
        None | Some(ResultsCommand::Ls(_)) => "results ls",
        Some(ResultsCommand::Rows(_)) => "results rows",
        Some(ResultsCommand::Export(_)) => "results export",
        Some(ResultsCommand::Facets(_)) => "results facets",
        Some(ResultsCommand::Show(_)) => "results show",
        Some(ResultsCommand::Run(_)) => "results run",
        Some(ResultsCommand::Schema(_)) => "results schema",
        Some(ResultsCommand::Import(_)) => "results import",
    }
}

/// Whether `command` reads results only, so it can run on the case files.
pub fn reads_only(command: &Command) -> bool {
    match command {
        Command::Results(args) => !matches!(args.command, Some(ResultsCommand::Import(_))),
        _ => false,
    }
}

/// Runs a reading `results` command straight on the case in `case_dir`.
pub fn read_only(case_dir: &Path, command: &Command) -> Result<Output, CliError> {
    let Command::Results(args) = command else {
        return Err(CliError::new(
            "usage",
            "只有 results 命令能直接读取案件文件",
        ));
    };
    let source = ResultSource::of_case(case_dir)?;
    read(
        &source,
        args.command
            .clone()
            .unwrap_or(ResultsCommand::Ls(LsArgs::default())),
    )
}

pub async fn run(exec: &Exec, args: ResultsArgs) -> Result<Output, CliError> {
    let command = args
        .command
        .unwrap_or(ResultsCommand::Ls(LsArgs::default()));
    if let ResultsCommand::Import(import) = command {
        let evidence = exec.resolve_default(import.evidence.as_deref()).await?;
        return crate::cli::json_output(
            crate::commands::analysis::bcp::bcp_import(
                exec.state(),
                evidence.image_id,
                Some(import.replace),
            )
            .await
            .map_err(|error| crate::cli::command_error(error).in_operation("bcp_import"))?,
        );
    }
    let source = ResultSource::of_exec(exec).await?;
    tokio::task::spawn_blocking(move || read(&source, command))
        .await
        .map_err(crate::cli::internal_error)?
}

/// Every `results` command but `import`.
fn read(source: &ResultSource, command: ResultsCommand) -> Result<Output, CliError> {
    match command {
        ResultsCommand::Ls(list) => list_results(source, &list),
        ResultsCommand::Rows(rows) => read_rows(source, &rows),
        ResultsCommand::Export(export) => export::export_rows(source, &export),
        ResultsCommand::Facets(facets) => {
            let (_, image_id) = source.resolve(facets.evidence.as_deref())?;
            let scope = bcp_scope(&facets.bcp_apps, facets.bcp_account.as_deref())?;
            crate::cli::json_output(analysis_query::column_values(
                &source.case_dir,
                &AnalysisColumnValuesQuery {
                    image_id: &image_id,
                    run_id: &facets.run_id,
                    record_type: &facets.record_type,
                    legacy: facets.legacy,
                    keyword: facets.keyword.as_deref(),
                    bcp_scope: scope.as_ref(),
                    group: facets.group.as_deref(),
                    column: &facets.column,
                    filters: column_filters(&facets.filters)?,
                    limit: facets.limit.clamp(1, MAX_PAGE_LIMIT),
                },
            )?)
        }
        ResultsCommand::Show(record) => {
            let (alias, image_id) = source.resolve(record.evidence.as_deref())?;
            let detail =
                analysis_query::record_detail(&source.case_dir, &image_id, &record.record_id)?;
            let Some(detail) = detail else {
                return Ok(Output::json(Value::Null));
            };
            let files = source::file_fields(&detail.columns);
            let mut value = serde_json::to_value(&detail)?;
            if let Some(sources) = value.pointer_mut("/record/sources") {
                address_sources(sources, &alias);
            }
            if let Some(values) = value.pointer_mut("/record/values") {
                source::address_file_values(values, &files, &alias);
            }
            Ok(Output::json(value))
        }
        ResultsCommand::Run(run) => {
            let (_, image_id) = source.resolve(run.evidence.as_deref())?;
            crate::cli::json_output(analysis_query::run_audit(
                &source.case_dir,
                &image_id,
                &run.run_id,
            )?)
        }
        ResultsCommand::Schema(schema) => record_schema(source, &schema),
        ResultsCommand::Import(_) => Err(CliError::new(
            "usage",
            "results import 要写入案件，不能在只读路径上运行",
        )),
    }
}

/// `results ls`: one row per record type per published run.
fn list_results(source: &ResultSource, list: &LsArgs) -> Result<Output, CliError> {
    let evidence = match &list.evidence {
        Some(alias) => vec![source.resolve(Some(alias))?],
        None => source.evidence.clone(),
    };
    let mut items = Vec::new();
    for (alias, image_id) in &evidence {
        // The tree's record types carry what a row adds: sub-items of the
        // group field and BCP partitions, and the results of older versions.
        let tree = analysis_query::analysis_tree(
            &source.case_dir,
            &[AnalysisTreeEvidence {
                image_id: image_id.to_string(),
                label: alias.clone(),
            }],
        )?;
        let mut leaves: Vec<&AnalysisTreeNode> = Vec::new();
        for target in tree.iter().flat_map(|evidence| &evidence.children) {
            for class in &target.children {
                leaves.extend(&class.children);
            }
        }
        let leaf = |run_id: &str, record_type: &str| {
            leaves
                .iter()
                .find(|leaf| leaf.run_id == run_id && leaf.artifact_type == record_type)
                .copied()
        };
        if let Some(connection) = source.records(image_id)? {
            for entry in result_read::entries(&connection)? {
                if list
                    .target
                    .as_deref()
                    .is_some_and(|target| entry.run.target.id != target)
                {
                    continue;
                }
                let node = leaf(&entry.run.run_id, &entry.record_type);
                items.push(json!({
                    "evidence": alias,
                    "target": entry.run.target,
                    "recordType": entry.record_type,
                    "label": entry.label,
                    "category": entry.category,
                    "count": entry.count,
                    "deleted": entry.deleted,
                    "groups": node.and_then(|node| node.groups.as_ref()),
                    "bcpGroups": node.and_then(|node| node.bcp_groups.as_ref()),
                    "runId": entry.run.run_id,
                    "analyzer": entry.run.analyzer,
                    "warningCount": entry.run.warning_count,
                    "syntheticBytes": entry.run.synthetic_bytes,
                    "stale": entry.run.stale,
                    "publishedAt": entry.run.published_at,
                    "legacy": false,
                }));
            }
        }
        if list.target.is_none() {
            for legacy in leaves.iter().filter(|leaf| leaf.legacy) {
                items.push(json!({
                    "evidence": alias,
                    "target": {"kind": "legacy", "id": legacy.source_node_id, "label": legacy.target_label},
                    "recordType": legacy.artifact_type,
                    "label": legacy.label,
                    "category": legacy.type_name,
                    "count": legacy.child_count,
                    "deleted": null,
                    "groups": null,
                    "bcpGroups": null,
                    "runId": legacy.run_id,
                    "analyzer": legacy.function,
                    "warningCount": 0,
                    "syntheticBytes": 0,
                    "stale": false,
                    "publishedAt": legacy.completed_at,
                    "legacy": true,
                }));
            }
        }
    }
    Ok(Output::json(json!({ "items": items })))
}

fn read_scope(scope: &ScopeArgs) -> ReadScope {
    ReadScope {
        record_type: scope.record_type.clone(),
        target: scope.target.clone(),
        analyzer: scope.analyzer.clone(),
        runs: scope.runs.clone(),
    }
}

/// The parsed filter options of `rows` and `export`.
struct Filters {
    filters: Vec<ColumnFilter>,
    bcp: Option<BcpRecordScope>,
}

impl Filters {
    fn parse(filter: &FilterArgs) -> Result<Self, CliError> {
        Ok(Self {
            filters: column_filters(&filter.filters)?,
            bcp: bcp_scope(&filter.bcp_apps, filter.bcp_account.as_deref())?,
        })
    }

    fn query<'a>(
        &'a self,
        scope: &'a ReadScope,
        filter: &'a FilterArgs,
        limit: i64,
        cursor: Option<&'a str>,
    ) -> RowsQuery<'a> {
        RowsQuery {
            scope,
            keyword: filter.keyword.as_deref(),
            filters: &self.filters,
            bcp_scope: self.bcp.as_ref(),
            group: filter.group.as_deref(),
            sort: filter.sort.as_deref(),
            descending: filter.desc,
            limit,
            cursor,
        }
    }
}

/// One page, or `notFound` naming the analyzers that produce the type.
fn page(
    source: &ResultSource,
    connection: &rusqlite::Connection,
    image_id: &str,
    query: &RowsQuery<'_>,
) -> Result<RowsPage, CliError> {
    match result_read::rows(connection, query)? {
        Resolved::Found(page) => Ok(page),
        Resolved::NotProduced => Err(source.not_produced(image_id, &query.scope.record_type)),
    }
}

/// `results rows`.
fn read_rows(source: &ResultSource, rows: &RowsArgs) -> Result<Output, CliError> {
    let (alias, image_id) = source.resolve(rows.scope.evidence.as_deref())?;
    if rows.legacy {
        return legacy_rows(source, &image_id, rows);
    }
    let Some(connection) = source.records(&image_id)? else {
        return Err(source.not_produced(&image_id, &rows.scope.record_type));
    };
    let scope = read_scope(&rows.scope);
    let filters = Filters::parse(&rows.filter)?;
    let mut current = page(
        source,
        &connection,
        &image_id,
        &filters.query(&scope, &rows.filter, rows.limit, rows.cursor.as_deref()),
    )?;
    if rows.all {
        while let Some(cursor) = current.next_cursor.take() {
            let next = page(
                source,
                &connection,
                &image_id,
                &filters.query(&scope, &rows.filter, MAX_PAGE_LIMIT, Some(cursor.as_str())),
            )?;
            current.items.extend(next.items);
            current.next_cursor = next.next_cursor;
        }
    }
    let files = source::file_fields(&current.columns);
    let mut value = serde_json::to_value(&current)?;
    value["evidence"] = json!(alias);
    if let Some(items) = value["items"].as_array_mut() {
        for item in items {
            address_sources(&mut item["sources"], &alias);
            source::address_file_values(&mut item["values"], &files, &alias);
        }
    }
    Ok(Output::json(value))
}

fn legacy_rows(source: &ResultSource, image_id: &str, rows: &RowsArgs) -> Result<Output, CliError> {
    let [run_id] = rows.scope.runs.as_slice() else {
        return Err(CliError::new(
            "usage",
            "--legacy 要用一个 --run 指定旧版本结果的运行（results ls 中的 runId）",
        ));
    };
    let filters = Filters::parse(&rows.filter)?;
    crate::cli::json_output(analysis_query::records_page(
        &source.case_dir,
        &AnalysisRecordsQuery {
            image_id,
            run_id,
            record_type: &rows.scope.record_type,
            legacy: true,
            keyword: rows.filter.keyword.as_deref(),
            filters: filters.filters,
            bcp_scope: filters.bcp.as_ref(),
            group: rows.filter.group.as_deref(),
            sort: rows.filter.sort.as_deref(),
            descending: rows.filter.desc,
            skip: rows.offset.max(0),
            limit: rows.limit.clamp(1, MAX_PAGE_LIMIT),
        },
    )?)
}

/// `results schema`: the newest published schema, else the one an
/// installed package declares.
fn record_schema(source: &ResultSource, schema: &SchemaArgs) -> Result<Output, CliError> {
    let (_, image_id) = source.resolve(schema.evidence.as_deref())?;
    let published = match source.records(&image_id)? {
        Some(connection) => result_read::schema(&connection, &schema.record_type)?,
        None => None,
    };
    let (found, origin) = match published {
        Some(found) => (found, "published"),
        None => match source
            .packages()
            .iter()
            .find_map(|definition| definition.manifest.record(&schema.record_type).cloned())
        {
            Some(found) => (found, "package"),
            None => return Err(source.not_produced(&image_id, &schema.record_type)),
        },
    };
    Ok(Output::json(json!({
        "recordType": found.record_type,
        "label": found.label,
        "source": origin,
        "title": found.title,
        "fields": record_query::columns(&found),
        "properties": found.properties,
        "messages": found.messages,
        "group": found.group,
        "deleted": found.deleted,
    })))
}

/// `--filter column=value` options as per-column filters: each column's values in
/// the order given (an empty value is the empty cells), the value split at the
/// first `=`.
fn column_filters(entries: &[String]) -> Result<Vec<ColumnFilter>, CliError> {
    let mut filters: Vec<ColumnFilter> = Vec::new();
    for entry in entries {
        let Some((column, value)) = entry
            .split_once('=')
            .filter(|(column, _)| !column.is_empty())
        else {
            return Err(CliError::new(
                "usage",
                format!("--filter 应写作 列=值：{entry}"),
            ));
        };
        match filters.iter_mut().find(|filter| filter.column == column) {
            Some(filter) if filter.values.iter().any(|item| item == value) => {}
            Some(filter) => filter.values.push(value.to_owned()),
            None => filters.push(ColumnFilter {
                column: column.to_owned(),
                values: vec![value.to_owned()],
            }),
        }
    }
    Ok(filters)
}

fn bcp_scope(apps: &[String], account: Option<&str>) -> Result<Option<BcpRecordScope>, CliError> {
    if apps.is_empty() && account.is_none() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(
        json!({"applications": apps, "account": account}),
    )?))
}

pub fn render(args: &ResultsArgs, value: &Value) -> Option<String> {
    match &args.command {
        None | Some(ResultsCommand::Ls(_)) => {
            let items = value["items"].as_array().map_or(&[][..], Vec::as_slice);
            if items.is_empty() {
                return Some("（还没有分析结果）\n".to_owned());
            }
            let rows: Vec<Value> = items
                .iter()
                .map(|item| {
                    json!({
                        "evidence": item["evidence"],
                        "target": item["target"]["label"],
                        "recordType": item["recordType"],
                        "label": item["label"],
                        "count": item["count"],
                        "deleted": item["deleted"],
                        "warningCount": item["warningCount"],
                        "runId": item["runId"],
                    })
                })
                .collect();
            Some(render::table(
                &rows,
                &[
                    ("检材", "evidence"),
                    ("目标", "target"),
                    ("记录类型", "recordType"),
                    ("名称", "label"),
                    ("条数", "count"),
                    ("已删除", "deleted"),
                    ("告警", "warningCount"),
                    ("运行", "runId"),
                ],
            ))
        }
        Some(ResultsCommand::Rows(_)) => {
            let columns = value["columns"].as_array().map_or(&[][..], Vec::as_slice);
            let shown: Vec<(String, String)> = columns
                .iter()
                .filter(|column| column["hidden"] != Value::Bool(true))
                .map(|column| (render::cell(&column["label"]), render::cell(&column["id"])))
                .collect();
            let rows: Vec<Value> = value["items"]
                .as_array()
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(|item| {
                    let mut row = item["values"].clone();
                    row["recordId"] = item["recordId"].clone();
                    row
                })
                .collect();
            let mut headers: Vec<(&str, &str)> = vec![("记录", "recordId")];
            headers.extend(
                shown
                    .iter()
                    .map(|(label, id)| (label.as_str(), id.as_str())),
            );
            let mut out = render::table(&rows, &headers);
            out.push_str(&format!(
                "共 {} 条{}\n",
                render::cell(&value["total"]),
                value["nextCursor"]
                    .as_str()
                    .map(|cursor| format!("；下一页：--cursor {cursor}"))
                    .unwrap_or_default()
            ));
            Some(out)
        }
        _ => None,
    }
}
