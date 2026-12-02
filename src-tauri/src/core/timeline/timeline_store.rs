//! Store timeline projections and queries in the evidence item's `timeline.db`.
//!
//! Timeline rows hold references plus display fields. For each source datatype, project `oid`
//! (source record key), `tid` (source task), `tl_time` (Unix seconds), `type` (datatype number),
//! `from_app` (source application), `content` (FullDesc summary), and `tl_flag` (time role). The
//! entire table can be rebuilt from source data through
//! [`crate::core::timeline::timeline_project`].
//!
//! One database per evidence item, with short rebuild batches and one IMMEDIATE transaction per
//! plugin completion. Projections for different evidence items use independent databases, removed
//! with the evidence. State polling, aggregation, and detail queries never create the database or
//! schema.
//!
//! - **Count.** Use `strftime('<fmt>', tl_time, 'unixepoch', '<tz> hours')` for time-zone-aware
//!   buckets from year down to second.
//! - **Details.** Filter by time range, from_app, and type, order by `tl_time desc` by default, and
//!   page with skip and limit. Use a matching COUNT for the total.
//! - **Types.** Group by `from_app, type` for two levels, application and data type.

mod write;
pub use write::{
    clear, delete_runs, insert_rows, meta_begin, meta_finish, meta_get, project_run_rows,
};
mod query;
pub use query::{count_buckets, export_rows, page, time_range, types};

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rusqlite::{types::Value, Connection, OptionalExtension, ToSql};
use serde::{Deserialize, Serialize};

use crate::core::casework::case_paths::EvidenceDb;
use crate::core::casework::evidence_db::{self, StoreSchema};
use crate::core::common::error::Failure;

/// `timeline.db` schema.
const SCHEMA: StoreSchema = StoreSchema {
    db: EvidenceDb::Timeline,
    // ASCII "LCTL".
    application_id: 0x4C43_544C,
    version: 1,
    ddl: r#"
        CREATE TABLE timeline (
            id INTEGER PRIMARY KEY,
            oid TEXT NOT NULL,
            tid TEXT NOT NULL DEFAULT '',
            "delete" INTEGER NOT NULL DEFAULT 0,
            tl_time INTEGER NOT NULL,
            from_app TEXT NOT NULL DEFAULT '',
            type INTEGER NOT NULL,
            tl_flag TEXT NOT NULL DEFAULT '',
            content TEXT NOT NULL DEFAULT '',
            extra TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX timeline_app_type ON timeline (from_app, type);
        CREATE INDEX timeline_deleted ON timeline ("delete");
        CREATE INDEX timeline_tid ON timeline (tid);
        CREATE INDEX timeline_time ON timeline (tl_time);

        CREATE TABLE timeline_build (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            status TEXT NOT NULL,
            error TEXT,
            started_ms INTEGER NOT NULL,
            finished_ms INTEGER,
            file_rows INTEGER NOT NULL DEFAULT 0,
            event_rows INTEGER NOT NULL DEFAULT 0,
            source_file_watermark TEXT NOT NULL DEFAULT '',
            source_event_watermark TEXT NOT NULL DEFAULT ''
        );
    "#,
    busy_timeout: Duration::from_secs(30),
};

// ── Datatype number registry ──

/// `file`: a row of a volume index (file system metadata), projected by its
/// modification time. Change and access times stay out of the timeline: each
/// data type binds one time field.
pub const DATA_TYPE_FILE: i32 = 1;
/// `plugin_event` covers timestamps with timeline roles in `records.db` and legacy plugin timeline
/// events in `analysis.db`.
pub const DATA_TYPE_PLUGIN_EVENT: i32 = 2;
/// Retained native NTFS change journal events (historical names and references).
pub const DATA_TYPE_NTFS_USN: i32 = 3;

/// Map datatype number to display name.
pub fn data_type_name(data_type: i32) -> String {
    match data_type {
        DATA_TYPE_FILE => "文件".to_string(),
        DATA_TYPE_PLUGIN_EVENT => "插件时间线".to_string(),
        DATA_TYPE_NTFS_USN => "NTFS 变更日志".to_string(),
        other => format!("未知类型 {other}"),
    }
}

// ── Snake-case wire types shared with src/lib/ipc/timeline.ts ──

/// One timeline projection row for the detail table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineRow {
    pub id: i64,
    /// The key of the source record: file → its node id in the volume index;
    /// plugin_event → event_id.
    pub oid: String,
    /// Source task. For plugin_event use run_id. File indexes have no task tid, so use an empty
    /// value.
    pub tid: String,
    /// Evidence item owning the database, filled in when reading.
    pub eid: String,
    /// Source record was deleted. Mirrors soft deletion in the `delete` column.
    pub deleted: bool,
    /// Unix seconds.
    pub tl_time: i64,
    pub from_app: String,
    pub data_type: i32,
    /// Time role such as creation, modification, or access. File rows always use modification.
    pub tl_flag: String,
    /// FullDesc summary composed from the description fields.
    pub content: String,
    pub extra: String,
}

/// Projection row to insert during a rebuild or incremental update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineInsertRow {
    pub oid: String,
    pub tid: String,
    pub deleted: bool,
    pub tl_time: i64,
    pub from_app: String,
    pub data_type: i32,
    pub tl_flag: String,
    pub content: String,
    pub extra: String,
}

/// Time bucket granularity from year to second. Defaults to Year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimelineUnit {
    #[default]
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

impl TimelineUnit {
    /// strftime format inserted into aggregation SQL.
    pub fn strftime_format(self) -> &'static str {
        match self {
            Self::Year => "%Y",
            Self::Month => "%Y-%m",
            Self::Day => "%Y-%m-%d",
            Self::Hour => "%Y-%m-%d %H",
            Self::Minute => "%Y-%m-%d %H:%M",
            Self::Second => "%Y-%m-%d %H:%M:%S",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Year => "year",
            Self::Month => "month",
            Self::Day => "day",
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
        }
    }

    /// Step down from Year through Month to Second. Second stays at the smallest granularity.
    pub fn drill_down(self) -> Self {
        match self {
            Self::Year => Self::Month,
            Self::Month => Self::Day,
            Self::Day => Self::Hour,
            Self::Hour => Self::Minute,
            Self::Minute | Self::Second => Self::Second,
        }
    }

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "year" => Ok(Self::Year),
            "month" => Ok(Self::Month),
            "day" => Ok(Self::Day),
            "hour" => Ok(Self::Hour),
            "minute" => Ok(Self::Minute),
            "second" => Ok(Self::Second),
            other => anyhow::bail!(Failure::invalid_input(format!("未知时间粒度：{other}"))),
        }
    }
}

/// One checked application and data type pair. Match the pair together to avoid an unintended
/// Cartesian product between separate lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineTypePair {
    pub from_app: String,
    pub data_type: i32,
}

/// Common filters for buckets, details, and export on one evidence timeline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimelineQuery {
    /// Inclusive range in Unix seconds.
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Hour offset to pass to strftime as the `'%+d hours'` modifier for bucket aggregation.
    pub time_zone_hours: i32,
    pub time_unit: TimelineUnit,
    /// from_app filter. Empty selects all applications.
    pub from_apps: Vec<String>,
    /// Datatype number filter. Empty selects all types.
    pub data_types: Vec<i32>,
    /// Filter exact (from_app, type) pairs from the two-level selector. A nonempty list takes
    /// precedence over both independent filters.
    pub pairs: Vec<TimelineTypePair>,
    /// content LIKE filter.
    pub text: Option<String>,
    /// Whether to include rows with deleted sources (`delete=1`).
    pub show_delete: bool,
}

/// One aggregated time bucket.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimelineBucket {
    pub date_str: String,
    pub count: u64,
}

/// Detail page with `skip`, `limit`, and sort direction. Defaults to `tl_time desc`.
#[derive(Debug, Clone)]
pub struct TimelinePageQuery {
    pub query: TimelineQuery,
    pub skip: u64,
    pub limit: u64,
    pub ascending: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimelineDataPage {
    pub items: Vec<TimelineRow>,
    pub total: u64,
}

/// Two-level grouping by application and data type.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimelineTypeInfo {
    pub data_type: i32,
    pub data_type_name: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimelineTypeGroup {
    pub from_app: String,
    pub types: Vec<TimelineTypeInfo>,
}

/// The single `timeline_build` metadata row for this evidence, tracking the rebuild task's state.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimelineMetaRow {
    /// `running` | `success` | `cancelled` | `failed`。
    pub status: String,
    pub error: Option<String>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    pub file_rows: u64,
    pub event_rows: u64,
    /// File source watermark from indexed volume snapshot times, used to detect staleness.
    pub source_file_watermark: String,
    /// Event watermark is the latest publication time among published `records.db` runs and
    /// completion time among legacy `analysis.db` runs.
    pub source_event_watermark: String,
}

// ── Connections and schema ──

/// Writer connection for rebuild tasks and plugin completion hooks. Create the database if needed.
pub fn open_writer(case_dir: &Path, image_id: &str) -> anyhow::Result<Connection> {
    evidence_db::open_writer(case_dir, image_id, &SCHEMA)
}

/// Reader connection. Return `None` if the evidence has no timeline yet.
pub fn open_reader(case_dir: &Path, image_id: &str) -> anyhow::Result<Option<Connection>> {
    evidence_db::open_reader(case_dir, image_id, &SCHEMA)
}

/// Writer for existing data only, such as orphan repair and cascaded task deletion. Does not create
/// a database.
pub fn open_existing(
    case_dir: &Path,
    image_id: &str,
    busy_timeout: Duration,
) -> anyhow::Result<Option<Connection>> {
    evidence_db::open_existing(case_dir, image_id, &SCHEMA, busy_timeout)
}

const ROW_COLUMNS: &str =
    "id, oid, tid, \"delete\", tl_time, from_app, type, tl_flag, content, extra";

#[cfg(test)]
mod tests;
