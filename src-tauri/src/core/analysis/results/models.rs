//! Analysis result projections shared by storage and IPC. LPP payloads and
//! record schemas stay in the plugin SDK; these models are what the result
//! tree, the record table and the record detail show.

pub use lovelycarve_plugin::schema::{MediaLayout, MessageLayout, PropertyLayout};
use serde::{Deserialize, Serialize};

/// A node of the result tree: evidence → target → category → record type,
/// each record type carrying the run that published it. Labels are the
/// defaults the plugin declared; the UI translates them with the package's
/// locale catalog.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisTreeNode {
    /// Stable id, composed level by level.
    pub node_id: String,
    /// `evidence`, `target`, `class` or `result`.
    pub kind: &'static str,
    pub label: String,
    pub image_id: String,
    /// The category (`baseinfo`, `vehicle`, …).
    pub type_name: String,
    pub plugin_id: String,
    pub analyzer: String,
    /// The analyzer's default name (result nodes; the UI groups a run's
    /// record types under it).
    pub analyzer_name: String,
    /// `<plugin id>/<analyzer>`.
    pub function: String,
    /// The analyzed file of a file run.
    pub source_node_id: Option<String>,
    /// What the run looked at (`Kali GNU/Linux · part:2`); empty for the
    /// whole evidence.
    pub target_label: String,
    /// The record type of a result node.
    pub artifact_type: String,
    /// The published run of a result node.
    pub run_id: String,
    /// When the run of a result node was published.
    pub completed_at: String,
    /// Result: records; evidence / target / class: children.
    pub child_count: u64,
    /// Warnings the run of a result node kept.
    pub warning_count: u64,
    /// The run of a result node read upstream runs that were run again
    /// since this run read them ("Dependency updated").
    pub stale: bool,
    /// A result of an earlier LovelyCarve version (`analysis.db`), shown
    /// read-only without schema or provenance.
    pub legacy: bool,
    /// The record type's icon (an SVG document) from its stored schema
    /// (result nodes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Records marked deleted, for record types that declare a deletion
    /// flag (result nodes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_count: Option<u64>,
    /// Sub-items by the values of the record type's group field (result
    /// nodes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<ResultGroups>,
    /// A BCP record type's application/account partitions in the published run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bcp_groups: Option<Vec<BcpRowGroup>>,
    pub children: Vec<AnalysisTreeNode>,
}

/// The sub-items of a record type: the values of its group field.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultGroups {
    /// The group field.
    pub column: RecordColumn,
    /// Most records first.
    pub values: Vec<ResultGroup>,
    /// More values exist than are listed; the record type itself still
    /// holds every record.
    pub truncated: bool,
}

/// One value of a group field.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultGroup {
    /// The value as the table shows it; `null` for records without one.
    pub value: serde_json::Value,
    /// The value as a records query takes it (`group`): `""` for records
    /// without one.
    pub filter: String,
    pub count: u64,
    /// Of `count`, the records marked deleted.
    pub deleted: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BcpRowGroup {
    /// Application code or name as exported. Empty for device-level records.
    pub application: String,
    /// A more specific application supported by metadata within the published run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identified_application: Option<String>,
    pub account: String,
    pub account_label: Option<String>,
    pub total: u64,
    pub deleted: u64,
}

/// Exact application/account scope within a published BCP record type.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BcpRecordScope {
    pub applications: Vec<String>,
    pub account: Option<String>,
}

/// A table column of a record type.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordColumn {
    pub id: String,
    pub label: String,
    /// The field kind (`text`, `timestamp`, `size`, …).
    pub kind: &'static str,
    pub key: bool,
    pub hidden: bool,
    pub timeline: Option<String>,
    pub choices: Vec<ColumnChoice>,
    /// The record type a `ref` column points to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ColumnChoice {
    pub id: String,
    pub label: String,
}

/// Where a record came from.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordSource {
    /// Volume key (`part:2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// Path inside that volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// File-tree node of the source file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One record of the table or the detail pane.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisRecord {
    pub record_id: String,
    pub run_id: String,
    pub record_type: String,
    pub title: String,
    /// `info` … `critical` when the analyzer rated the record.
    pub severity: Option<String>,
    /// Values by column id.
    pub values: serde_json::Map<String, serde_json::Value>,
    pub sources: Vec<RecordSource>,
    pub image_id: String,
    pub legacy: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisRecordsPage {
    pub total: u64,
    pub columns: Vec<RecordColumn>,
    pub properties: Option<PropertyLayout>,
    /// The conversation layout the record type declares.
    pub messages: Option<MessageLayout>,
    /// The field that splits the record type into sub-items.
    pub group: Option<String>,
    /// The `bool` field marking deleted records.
    pub deleted: Option<String>,
    /// The `file` or `blob` field shown as the record's media.
    pub media: Option<MediaLayout>,
    /// Trait → role → field id.
    pub traits: crate::core::analysis::results::record_query::Traits,
    pub items: Vec<AnalysisRecord>,
}

impl AnalysisRecordsPage {
    /// A page without records or columns.
    pub fn empty() -> Self {
        Self {
            total: 0,
            columns: Vec::new(),
            properties: None,
            messages: None,
            group: None,
            deleted: None,
            media: None,
            traits: Default::default(),
            items: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisRecordDetail {
    pub record: AnalysisRecord,
    pub columns: Vec<RecordColumn>,
}
