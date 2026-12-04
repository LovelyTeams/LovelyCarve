//! The timeline of an evidence item: immutable columnar segments under
//! `evidence/<uid>/timeline/` and, in `timeline.db`, the manifest that names
//! the current ones.
//!
//! A segment (`case_columns::timeline`) holds events sorted by time. An
//! evidence's timeline is one base segment — the file events of its volume
//! indexes and the retained NTFS change journal events, written by a
//! rebuild — and one segment per plugin run with timeline points, written
//! when the run is published. A run without points has a manifest row and no
//! file. Queries read the segments named in the manifest as one timeline,
//! ordered by (time, segment, row); a row's `id` is the segment's manifest
//! sequence number and the row (`seq << 32 | row`), stable for as long as the
//! segment is current.
//!
//! Every segment is laid out in memory, written to `staging/`, fully checked,
//! moved into the timeline directory and then named in the manifest in one
//! transaction; the files it replaces are deleted after the commit, and what
//! cannot be deleted yet is collected when the case next opens. Nothing is
//! updated in place. A rebuild that fails or is cancelled publishes nothing:
//! the timeline it was to replace keeps serving.
//!
//! Queries keep the meaning the SQL projection had, pinned by
//! `reference_tests.rs` against that SQL: time bounds are inclusive, the
//! (from_app, type) pairs of the two-level selector take precedence over the
//! separate lists, the text filter compares like SQLite's `LIKE` (ASCII
//! letters ignore case), and bucket keys are SQLite's `strftime` output.

mod manifest;
mod segments;
mod view;

pub(crate) use manifest::{
    load as load_manifest, max_seq, publish_rebuild, publish_run, record_build, remove_runs,
    NewSegment,
};
pub use manifest::{BuildRecord, Manifest, SegmentKind, SegmentRecord};
pub(crate) use segments::{remove_segment_files, write_segment};
pub use view::TimelineView;

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::core::casework::case_paths::{self, EvidenceDb};
use crate::core::casework::evidence_db::{self, StoreSchema};
use crate::core::common::error::Failure;

/// `timeline.db` schema: the manifest.
const SCHEMA: StoreSchema = StoreSchema {
    db: EvidenceDb::Timeline,
    // ASCII "LCTL".
    application_id: 0x4C43_544C,
    version: 2,
    ddl: r#"
        CREATE TABLE timeline_segment (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL CHECK (kind IN ('base', 'run')),
            run_id TEXT NOT NULL DEFAULT '',
            -- The segment file in the timeline directory; NULL for a run
            -- without timeline points.
            file TEXT,
            rows INTEGER NOT NULL,
            file_rows INTEGER NOT NULL DEFAULT 0,
            -- Base: the file watermark of the rebuild. Run: its publication.
            source TEXT NOT NULL DEFAULT ''
        );
        CREATE UNIQUE INDEX timeline_segment_base ON timeline_segment (kind)
            WHERE kind = 'base';
        CREATE UNIQUE INDEX timeline_segment_run ON timeline_segment (run_id)
            WHERE kind = 'run';

        CREATE TABLE timeline_build (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            status TEXT NOT NULL,
            error TEXT,
            started_ms INTEGER NOT NULL,
            finished_ms INTEGER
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

/// One timeline row for the detail table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineRow {
    /// The segment's manifest sequence number and the row, `seq << 32 | row`.
    pub id: i64,
    /// The key of the source record: file → its node id in the volume index;
    /// plugin_event → event_id.
    pub oid: String,
    /// Source task. For plugin_event use run_id. File indexes have no task tid, so use an empty
    /// value.
    pub tid: String,
    /// Evidence item owning the timeline, filled in when reading.
    pub eid: String,
    /// Source record was deleted.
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

/// One event to project into a segment.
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

impl TimelineInsertRow {
    pub(crate) fn fields(&self) -> case_columns::timeline::EventFields<'_> {
        case_columns::timeline::EventFields {
            time: self.tl_time,
            from_app: &self.from_app,
            data_type: self.data_type,
            tl_flag: &self.tl_flag,
            tid: &self.tid,
            deleted: self.deleted,
            oid: &self.oid,
            content: &self.content,
            extra: &self.extra,
        }
    }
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
    /// The `strftime` format whose output the bucket keys are.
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

    pub(crate) fn bucket_unit(self) -> case_columns::BucketUnit {
        match self {
            Self::Year => case_columns::BucketUnit::Year,
            Self::Month => case_columns::BucketUnit::Month,
            Self::Day => case_columns::BucketUnit::Day,
            Self::Hour => case_columns::BucketUnit::Hour,
            Self::Minute => case_columns::BucketUnit::Minute,
            Self::Second => case_columns::BucketUnit::Second,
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
    /// Hour offset of the bucket boundaries, as strftime's `'%+d hours'` modifier applies it.
    pub time_zone_hours: i32,
    pub time_unit: TimelineUnit,
    /// from_app filter. Empty selects all applications.
    pub from_apps: Vec<String>,
    /// Datatype number filter. Empty selects all types.
    pub data_types: Vec<i32>,
    /// Filter exact (from_app, type) pairs from the two-level selector. A nonempty list takes
    /// precedence over both independent filters.
    pub pairs: Vec<TimelineTypePair>,
    /// Content filter: events whose content contains this text, ASCII letters ignoring case.
    pub text: Option<String>,
    /// Whether to include rows with deleted sources.
    pub show_delete: bool,
}

impl TimelineQuery {
    /// Whether the events of (`from_app`, `data_type`) are kept: by the pairs
    /// when there are any, otherwise by the application and type lists.
    pub fn keeps_group(&self, from_app: &str, data_type: i32) -> bool {
        if !self.pairs.is_empty() {
            return self
                .pairs
                .iter()
                .any(|pair| pair.from_app == from_app && pair.data_type == data_type);
        }
        (self.from_apps.is_empty() || self.from_apps.iter().any(|app| app == from_app))
            && (self.data_types.is_empty() || self.data_types.contains(&data_type))
    }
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

/// The state of an evidence's timeline: its last build, and the counts and
/// source watermarks of the segments that serve it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimelineMetaRow {
    /// The last rebuild: `success` | `cancelled` | `failed`.
    pub status: String,
    pub error: Option<String>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    /// File events being served.
    pub file_rows: u64,
    /// Journal and plugin events being served.
    pub event_rows: u64,
    /// File source watermark from indexed volume snapshot times, used to detect staleness.
    pub source_file_watermark: String,
    /// The latest publication among the projected plugin runs.
    pub source_event_watermark: String,
}

// ── Connections ──

/// Writer connection for rebuild tasks and plugin completion hooks. Creates the manifest if
/// needed.
pub fn open_writer(case_dir: &Path, image_id: &str) -> anyhow::Result<Connection> {
    evidence_db::open_writer(case_dir, image_id, &SCHEMA)
}

/// Reader connection. `None` if the evidence has no timeline yet.
pub fn open_reader(case_dir: &Path, image_id: &str) -> anyhow::Result<Option<Connection>> {
    evidence_db::open_reader(case_dir, image_id, &SCHEMA)
}

/// Writer for an existing manifest only, such as cascaded task deletion. Does not create one.
pub fn open_existing(
    case_dir: &Path,
    image_id: &str,
    busy_timeout: Duration,
) -> anyhow::Result<Option<Connection>> {
    evidence_db::open_existing(case_dir, image_id, &SCHEMA, busy_timeout)
}

/// Cleans up an evidence's timeline when its case opens: a manifest this
/// build cannot read, or one naming a segment that is missing or not a
/// segment this build reads, is dropped with every segment (the timeline is
/// derived and is built again), and segment files the manifest does not name
/// are deleted. Failures are logged; what is left is cleaned up next time.
pub fn heal(case_dir: &Path, image_id: &str) {
    let manifest_path = case_paths::evidence_db_path(case_dir, image_id, EvidenceDb::Timeline);
    let directory = case_paths::timeline_dir(case_dir, image_id);
    let named = match open_reader(case_dir, image_id) {
        Ok(Some(conn)) => manifest::load(&conn).and_then(|manifest| {
            let files = manifest.files();
            for file in &files {
                case_columns::timeline::Segment::open(&directory.join(file))
                    .with_context(|| format!("segment {file}"))?;
            }
            Ok(files)
        }),
        Ok(None) => Ok(Vec::new()),
        Err(error) => Err(error),
    };
    let named = match named {
        Ok(named) => named,
        Err(error) => {
            tracing::info!("timeline: dropping unreadable timeline of {image_id}: {error:#}");
            if let Err(error) = case_paths::remove_database_files(&manifest_path) {
                tracing::warn!("timeline: remove {}: {error}", manifest_path.display());
            }
            Vec::new()
        }
    };
    segments::sweep(&directory, &named);
}

#[cfg(test)]
mod reference_tests;
#[cfg(test)]
mod tests;
