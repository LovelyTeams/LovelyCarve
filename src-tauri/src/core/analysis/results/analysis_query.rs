//! Query the analysis results tree, record pages, record details, and run audits.
//!
//! The tree groups evidence, target (detected system, analyzed file, or whole evidence), category,
//! and record type. A record-type node holds its publishing run. There is one published run per
//! job, or the latest run for each legacy plugin, function, and input file. Current results come
//! from `records.db` through [`result_read`] and [`record_query`]. Legacy results are available
//! read-only through `analysis.db` and [`legacy_query`]. The plugin declares node names and
//! columns.

use std::path::Path;

use lovelycarve_plugin::descriptor::{EVIDENCE_TARGET, FILE_TARGET};

use crate::core::analysis::results::{
    bcp_groups,
    legacy_query::{self, LegacyRecordsQuery},
    models::{
        AnalysisRecord, AnalysisRecordDetail, AnalysisRecordsPage, AnalysisTreeNode, BcpRecordScope,
    },
    record_groups,
    record_query::{
        self, ColumnFilter, ColumnValues, ColumnValuesQuery, PublishedRun, RecordsQuery, RunAudit,
        RunRecordType, StoredRecord,
    },
    result_read,
};

/// An evidence item of the case, as the tree shows it.
pub struct AnalysisTreeEvidence {
    pub image_id: String,
    pub label: String,
}

/// The whole result tree (see [`AnalysisTreeNode`]): per evidence item its
/// targets, under each the categories, under those the record types with
/// records, each carrying the run that published it. Built from the same
/// listing as the CLI's `results ls` ([`result_read::published_types`]).
/// Evidence without results is left out.
pub fn analysis_tree(
    case_dir: &Path,
    evidence: &[AnalysisTreeEvidence],
) -> anyhow::Result<Vec<AnalysisTreeNode>> {
    let mut tree = Vec::new();
    for item in evidence {
        let mut targets: Vec<AnalysisTreeNode> = Vec::new();
        if let Some(connection) = record_query::open(case_dir, &item.image_id)? {
            let mut by_run: Vec<(PublishedRun, Vec<AnalysisTreeNode>)> = Vec::new();
            for found in result_read::published_types(&connection)? {
                // A run that found nothing still shows when it kept warnings.
                if found.stored.record_count == 0 && found.run.warning_count == 0 {
                    continue;
                }
                let (run, stored) = (&found.run, &found.stored);
                let is_bcp = run.plugin_id == crate::core::analysis::bcp::import::BCP_PLUGIN_ID;
                let mut result = result_node(&item.image_id, run, stored);
                result.deleted_count =
                    record_groups::deleted_count(&connection, &run.run_id, stored)?;
                result.groups = record_groups::groups(&connection, &run.run_id, stored)?;
                if is_bcp {
                    result.bcp_groups = bcp_groups::groups(&connection, &run.run_id, stored)?;
                }
                match by_run
                    .iter_mut()
                    .find(|(known, _)| known.run_id == run.run_id)
                {
                    Some((_, results)) => results.push(result),
                    None => by_run.push((run.clone(), vec![result])),
                }
            }
            for (run, mut results) in by_run {
                if run.plugin_id == crate::core::analysis::bcp::import::BCP_PLUGIN_ID {
                    bcp_groups::identify_messaging_groups(&mut results);
                }
                let target = target_entry(&mut targets, &item.image_id, &target_of(&run, item));
                for result in results {
                    class_entry(target, &item.image_id, &run.category)
                        .children
                        .push(result);
                }
            }
        }
        for (category, function) in legacy_query::function_nodes(case_dir, &item.image_id)? {
            let label = if function.target_label.is_empty() {
                item.label.clone()
            } else {
                function.target_label.clone()
            };
            let target = target_entry(
                &mut targets,
                &item.image_id,
                &TreeTarget {
                    key: format!(
                        "legacy:{}",
                        function.source_node_id.as_deref().unwrap_or_default()
                    ),
                    label,
                    source_node_id: function.source_node_id.clone(),
                },
            );
            let class = class_entry(target, &item.image_id, &category);
            for mut result in function.children {
                result.type_name = category.clone();
                result.target_label = function.target_label.clone();
                result.completed_at = function.completed_at.clone();
                result.analyzer_name = function.label.clone();
                class.children.push(result);
            }
        }
        if targets.is_empty() {
            continue;
        }
        for target in &mut targets {
            for class in &mut target.children {
                class.child_count = class.children.len() as u64;
            }
            target.child_count = target.children.len() as u64;
        }
        tree.push(AnalysisTreeNode {
            child_count: targets.len() as u64,
            children: targets,
            ..node(
                item.image_id.clone(),
                "evidence",
                item.label.clone(),
                &item.image_id,
            )
        });
    }
    Ok(tree)
}

/// What a target node of the tree stands for.
struct TreeTarget {
    /// Unique within the evidence.
    key: String,
    label: String,
    source_node_id: Option<String>,
}

/// Whether a run's target is a file. Runs before targets had kinds recorded
/// `files` (and `system` for a system, now `os.<family>`).
fn is_file_target(kind: &str) -> bool {
    kind == FILE_TARGET || kind == "files"
}

/// A target node groups runs by target id, whatever kind their run recorded,
/// so a system's earlier runs (`system`) and later ones (`os.linux`) share
/// one node.
fn target_of(run: &PublishedRun, evidence: &AnalysisTreeEvidence) -> TreeTarget {
    let key = if run.target.kind == EVIDENCE_TARGET {
        EVIDENCE_TARGET.to_owned()
    } else if is_file_target(&run.target.kind) {
        format!("{FILE_TARGET}:{}", run.target.id)
    } else {
        format!("target:{}", run.target.id)
    };
    TreeTarget {
        key,
        label: if run.target.label.is_empty() || run.target.kind == EVIDENCE_TARGET {
            evidence.label.clone()
        } else {
            run.target.label.clone()
        },
        source_node_id: (is_file_target(&run.target.kind) && !run.target.id.is_empty())
            .then(|| run.target.id.clone()),
    }
}

/// A node with only its identity and label set.
fn node(node_id: String, kind: &'static str, label: String, image_id: &str) -> AnalysisTreeNode {
    AnalysisTreeNode {
        node_id,
        kind,
        label,
        image_id: image_id.to_owned(),
        type_name: String::new(),
        plugin_id: String::new(),
        analyzer: String::new(),
        analyzer_name: String::new(),
        function: String::new(),
        source_node_id: None,
        target_label: String::new(),
        artifact_type: String::new(),
        run_id: String::new(),
        completed_at: String::new(),
        child_count: 0,
        warning_count: 0,
        stale: false,
        legacy: false,
        icon: None,
        deleted_count: None,
        groups: None,
        bcp_groups: None,
        children: Vec::new(),
    }
}

/// The target node for `target`, added in first-seen order.
fn target_entry<'a>(
    targets: &'a mut Vec<AnalysisTreeNode>,
    image_id: &str,
    target: &TreeTarget,
) -> &'a mut AnalysisTreeNode {
    let node_id = format!("{image_id}::target::{}", target.key);
    let position = match targets.iter().position(|known| known.node_id == node_id) {
        Some(position) => position,
        None => {
            targets.push(AnalysisTreeNode {
                target_label: target.label.clone(),
                source_node_id: target.source_node_id.clone(),
                ..node(node_id, "target", target.label.clone(), image_id)
            });
            targets.len() - 1
        }
    };
    &mut targets[position]
}

/// The category node `category` under a target, added in first-seen order.
fn class_entry<'a>(
    target: &'a mut AnalysisTreeNode,
    image_id: &str,
    category: &str,
) -> &'a mut AnalysisTreeNode {
    let node_id = format!("{}::{category}", target.node_id);
    let position = match target
        .children
        .iter()
        .position(|known| known.node_id == node_id)
    {
        Some(position) => position,
        None => {
            target.children.push(AnalysisTreeNode {
                type_name: category.to_owned(),
                target_label: target.target_label.clone(),
                ..node(node_id, "class", category.to_owned(), image_id)
            });
            target.children.len() - 1
        }
    };
    &mut target.children[position]
}

/// A record type of a published run, with the run's identity, warnings and
/// publication time.
fn result_node(image_id: &str, run: &PublishedRun, stored: &RunRecordType) -> AnalysisTreeNode {
    let record_type = &stored.schema.record_type;
    AnalysisTreeNode {
        type_name: run.category.clone(),
        plugin_id: run.plugin_id.clone(),
        analyzer: run.analyzer.clone(),
        analyzer_name: run.analyzer_name.clone(),
        function: format!("{}/{}", run.plugin_id, run.analyzer),
        source_node_id: (is_file_target(&run.target.kind) && !run.target.id.is_empty())
            .then(|| run.target.id.clone()),
        target_label: run.target.label.clone(),
        artifact_type: record_type.clone(),
        run_id: run.run_id.clone(),
        completed_at: run.published_at.clone(),
        child_count: stored.record_count,
        warning_count: run.warning_count,
        stale: run.stale,
        icon: stored.schema.icon.clone(),
        ..node(
            format!("{image_id}::{}::{record_type}", run.job_key),
            "result",
            stored.schema.label.clone(),
            image_id,
        )
    }
}

/// A page of one record type of one run (the run the tree node pins, so
/// paging never mixes two publications).
pub struct AnalysisRecordsQuery<'a> {
    pub image_id: &'a str,
    pub run_id: &'a str,
    pub record_type: &'a str,
    pub legacy: bool,
    pub keyword: Option<&'a str>,
    /// Checked values per column. Legacy results ignore these filters.
    pub filters: Vec<ColumnFilter>,
    pub bcp_scope: Option<&'a BcpRecordScope>,
    /// The selected sub-item of the record type's group field.
    pub group: Option<&'a str>,
    /// A column id, or `title`.
    pub sort: Option<&'a str>,
    pub descending: bool,
    pub skip: i64,
    pub limit: i64,
}

pub fn records_page(
    case_dir: &Path,
    query: &AnalysisRecordsQuery<'_>,
) -> anyhow::Result<AnalysisRecordsPage> {
    if query.legacy {
        anyhow::ensure!(query.bcp_scope.is_none(), "旧分析结果没有 BCP 应用分组");
        anyhow::ensure!(query.group.is_none(), "旧分析结果没有分组字段");
        return legacy_query::records_page(
            case_dir,
            &LegacyRecordsQuery {
                image_id: query.image_id,
                run_id: query.run_id,
                record_type: query.record_type,
                keyword: query.keyword,
                sort: query.sort,
                descending: query.descending,
                skip: query.skip,
                limit: query.limit,
            },
        );
    }
    let Some(connection) = record_query::open(case_dir, query.image_id)? else {
        return Ok(AnalysisRecordsPage::empty());
    };
    let page = record_query::records_page(
        &connection,
        &RecordsQuery {
            run_id: query.run_id,
            record_type: query.record_type,
            keyword: query.keyword,
            filters: &query.filters,
            bcp_scope: query.bcp_scope,
            group: query.group,
            sort: query.sort,
            descending: query.descending,
            skip: query.skip,
            limit: query.limit,
        },
    )?;
    Ok(AnalysisRecordsPage {
        total: page.total,
        columns: page.columns,
        properties: page.properties,
        messages: page.messages,
        group: page.group,
        deleted: page.deleted,
        media: page.media,
        traits: page.traits,
        items: page
            .items
            .into_iter()
            .map(|record| analysis_record(record, query.image_id))
            .collect(),
    })
}

/// Distinct column values for the filter checklist. Legacy results have no structured columns, so
/// return an empty list.
pub struct AnalysisColumnValuesQuery<'a> {
    pub image_id: &'a str,
    pub run_id: &'a str,
    pub record_type: &'a str,
    pub legacy: bool,
    pub keyword: Option<&'a str>,
    pub bcp_scope: Option<&'a BcpRecordScope>,
    /// The selected sub-item of the record type's group field.
    pub group: Option<&'a str>,
    pub column: &'a str,
    pub filters: Vec<ColumnFilter>,
    pub limit: i64,
}

pub fn column_values(
    case_dir: &Path,
    query: &AnalysisColumnValuesQuery<'_>,
) -> anyhow::Result<ColumnValues> {
    if query.legacy {
        return Ok(ColumnValues {
            total: 0,
            truncated: false,
            values: Vec::new(),
        });
    }
    let Some(connection) = record_query::open(case_dir, query.image_id)? else {
        return Ok(ColumnValues {
            total: 0,
            truncated: false,
            values: Vec::new(),
        });
    };
    record_query::column_values(
        &connection,
        &ColumnValuesQuery {
            run_id: query.run_id,
            record_type: query.record_type,
            keyword: query.keyword,
            bcp_scope: query.bcp_scope,
            group: query.group,
            column: query.column,
            filters: &query.filters,
            limit: query.limit,
        },
    )
}

/// One record by id: a number is a `records.db` record, anything else a
/// legacy artifact id.
pub fn record_detail(
    case_dir: &Path,
    image_id: &str,
    record_id: &str,
) -> anyhow::Result<Option<AnalysisRecordDetail>> {
    if let Ok(record_id) = record_id.parse::<i64>() {
        let Some(connection) = record_query::open(case_dir, image_id)? else {
            return Ok(None);
        };
        return Ok(record_query::record_detail(&connection, record_id)?.map(
            |(record, columns)| AnalysisRecordDetail {
                record: analysis_record(record, image_id),
                columns,
            },
        ));
    }
    Ok(legacy_query::record_detail(case_dir, image_id, record_id)?
        .map(|(record, columns)| AnalysisRecordDetail { record, columns }))
}

/// The audit of one run (inputs, options, warnings, read faults).
pub fn run_audit(
    case_dir: &Path,
    image_id: &str,
    run_id: &str,
) -> anyhow::Result<Option<RunAudit>> {
    let Some(connection) = record_query::open(case_dir, image_id)? else {
        return Ok(None);
    };
    record_query::run_audit(&connection, run_id)
}

fn analysis_record(record: StoredRecord, image_id: &str) -> AnalysisRecord {
    AnalysisRecord {
        record_id: record.record_id,
        run_id: record.run_id,
        record_type: record.record_type,
        title: record.title,
        severity: record.severity,
        values: record.values,
        sources: record.sources,
        image_id: image_id.to_owned(),
        legacy: false,
    }
}
