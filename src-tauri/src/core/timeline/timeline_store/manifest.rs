//! The manifest in `timeline.db`: which segments serve the timeline, and the
//! last rebuild.
//!
//! Every change is one `BEGIN IMMEDIATE` transaction and returns the files it
//! retired, for the caller to delete after the commit. The write lock orders
//! a rebuild's commit against the hooks of plugin runs published meanwhile:
//! the rebuild replaces only the rows that existed when it started, so a run
//! a hook added during the rebuild keeps its row.

use rusqlite::{params, Connection, OptionalExtension};

use crate::core::casework::evidence_db;

/// What a segment covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    /// The file events and change journal events of the evidence.
    Base,
    /// The timeline points of one plugin run.
    Run,
}

impl SegmentKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Run => "run",
        }
    }

    fn parse(text: &str) -> rusqlite::Result<Self> {
        match text {
            "base" => Ok(Self::Base),
            "run" => Ok(Self::Run),
            other => Err(rusqlite::Error::InvalidColumnType(
                1,
                format!("segment kind {other}"),
                rusqlite::types::Type::Text,
            )),
        }
    }
}

/// One row of the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentRecord {
    /// Ascending in publication order, never reused.
    pub seq: i64,
    pub kind: SegmentKind,
    /// The plugin run of a run segment; empty for the base.
    pub run_id: String,
    /// The file in the timeline directory; `None` for a run without points.
    pub file: Option<String>,
    pub rows: u64,
    /// Rows of the base that are file events.
    pub file_rows: u64,
    /// Base: the file watermark of the rebuild. Run: its publication time.
    pub source: String,
}

/// The last rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRecord {
    /// `success` | `cancelled` | `failed`.
    pub status: String,
    pub error: Option<String>,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
}

/// The whole manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    /// In `seq` order.
    pub segments: Vec<SegmentRecord>,
    pub build: Option<BuildRecord>,
}

impl Manifest {
    pub fn base(&self) -> Option<&SegmentRecord> {
        self.segments
            .iter()
            .find(|segment| segment.kind == SegmentKind::Base)
    }

    pub fn runs(&self) -> impl Iterator<Item = &SegmentRecord> {
        self.segments
            .iter()
            .filter(|segment| segment.kind == SegmentKind::Run)
    }

    /// The files of every segment.
    pub fn files(&self) -> Vec<String> {
        self.segments
            .iter()
            .filter_map(|segment| segment.file.clone())
            .collect()
    }
}

/// A segment about to be named in the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewSegment {
    pub kind: SegmentKind,
    pub run_id: String,
    pub file: Option<String>,
    pub rows: u64,
    pub file_rows: u64,
    pub source: String,
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn stored(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(crate) fn load(conn: &Connection) -> anyhow::Result<Manifest> {
    let mut statement = conn.prepare(
        "SELECT seq, kind, run_id, file, rows, file_rows, source
         FROM timeline_segment ORDER BY seq",
    )?;
    let segments = statement
        .query_map([], |row| {
            Ok(SegmentRecord {
                seq: row.get(0)?,
                kind: SegmentKind::parse(&row.get::<_, String>(1)?)?,
                run_id: row.get(2)?,
                file: row.get(3)?,
                rows: count(row.get(4)?),
                file_rows: count(row.get(5)?),
                source: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let build = conn
        .query_row(
            "SELECT status, error, started_ms, finished_ms FROM timeline_build WHERE singleton = 1",
            [],
            |row| {
                Ok(BuildRecord {
                    status: row.get(0)?,
                    error: row.get(1)?,
                    started_ms: row.get(2)?,
                    finished_ms: row.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(Manifest { segments, build })
}

/// The highest `seq` in use: rows up to it existed when a rebuild started.
pub(crate) fn max_seq(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM timeline_segment",
        [],
        |row| row.get(0),
    )?)
}

fn insert(conn: &Connection, segment: &NewSegment) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO timeline_segment (kind, run_id, file, rows, file_rows, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            segment.kind.as_str(),
            segment.run_id,
            segment.file,
            stored(segment.rows),
            stored(segment.file_rows),
            segment.source,
        ],
    )?;
    Ok(())
}

/// Deletes the rows `filter` selects and returns their files.
fn delete_where(
    conn: &Connection,
    filter: &str,
    values: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<String>> {
    let files = {
        let mut statement =
            conn.prepare(&format!("SELECT file FROM timeline_segment WHERE {filter}"))?;
        let rows = statement.query_map(values, |row| row.get::<_, Option<String>>(0))?;
        rows.filter_map(Result::transpose)
            .collect::<Result<Vec<_>, _>>()?
    };
    conn.execute(
        &format!("DELETE FROM timeline_segment WHERE {filter}"),
        values,
    )?;
    Ok(files)
}

/// Replaces the timeline with a rebuild's segments: every row up to
/// `started_seq` goes, the new base and runs come in, except runs a hook
/// published during the rebuild (their newer rows stay and the rebuild's
/// file for them is retired). Records the build as a success. Returns the
/// retired files.
pub(crate) fn publish_rebuild(
    conn: &Connection,
    started_seq: i64,
    base: &NewSegment,
    runs: &[NewSegment],
    build: &BuildRecord,
) -> anyhow::Result<Vec<String>> {
    let tx = evidence_db::write_transaction(conn)?;
    let mut retired = delete_where(&tx, "seq <= ?1", &[&started_seq])?;
    let newer: std::collections::HashSet<String> = {
        let mut statement = tx.prepare("SELECT run_id FROM timeline_segment WHERE kind = 'run'")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    // A base written by a hook cannot exist, but a stray one must not block the insert.
    retired.extend(delete_where(&tx, "kind = 'base'", &[])?);
    insert(&tx, base)?;
    for run in runs {
        if newer.contains(&run.run_id) {
            retired.extend(run.file.clone());
        } else {
            insert(&tx, run)?;
        }
    }
    write_build(&tx, build)?;
    tx.commit()?;
    Ok(retired)
}

/// Names a published run's segment, replacing the segments of the runs it
/// supersedes. `None` (and nothing changed) when the timeline has no base
/// yet: the first rebuild projects the run. Returns the retired files.
pub(crate) fn publish_run(
    conn: &Connection,
    run: &NewSegment,
    superseded: &[String],
) -> anyhow::Result<Option<Vec<String>>> {
    let tx = evidence_db::write_transaction(conn)?;
    let has_base: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM timeline_segment WHERE kind = 'base')",
        [],
        |row| row.get(0),
    )?;
    if !has_base {
        return Ok(None);
    }
    let mut retired = Vec::new();
    for run_id in superseded.iter().chain(std::iter::once(&run.run_id)) {
        retired.extend(delete_where(
            &tx,
            "kind = 'run' AND run_id = ?1",
            &[run_id],
        )?);
    }
    insert(&tx, run)?;
    tx.commit()?;
    Ok(Some(retired))
}

/// Drops the segments of `run_ids`. Returns the retired files.
pub(crate) fn remove_runs(conn: &Connection, run_ids: &[String]) -> anyhow::Result<Vec<String>> {
    let tx = evidence_db::write_transaction(conn)?;
    let mut retired = Vec::new();
    for run_id in run_ids {
        retired.extend(delete_where(
            &tx,
            "kind = 'run' AND run_id = ?1",
            &[run_id],
        )?);
    }
    tx.commit()?;
    Ok(retired)
}

fn write_build(conn: &Connection, build: &BuildRecord) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO timeline_build (singleton, status, error, started_ms, finished_ms)
         VALUES (1, ?1, ?2, ?3, ?4)
         ON CONFLICT (singleton) DO UPDATE SET
            status = excluded.status, error = excluded.error,
            started_ms = excluded.started_ms, finished_ms = excluded.finished_ms",
        params![
            build.status,
            build.error,
            build.started_ms,
            build.finished_ms
        ],
    )?;
    Ok(())
}

/// Records a rebuild that published nothing (failed or cancelled).
pub(crate) fn record_build(conn: &Connection, build: &BuildRecord) -> anyhow::Result<()> {
    write_build(conn, build)
}
