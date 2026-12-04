//! Timeline projection engine.
//!
//! Two ways to populate the timeline (`timeline_store` holds the segments).
//!
//! - **Rebuild task.** One base segment from every published volume index
//!   (file events) and the retained NTFS change journals of the loaded image,
//!   then one segment per projected plugin run: the published runs of the
//!   evidence's `records.db` and the legacy runs of its `analysis.db`. The
//!   new segments replace the whole timeline in one manifest transaction.
//!   [`run_rebuild`] is idempotent; one that fails or is cancelled publishes
//!   nothing, and the timeline it was to replace keeps serving.
//! - **Incremental publication.** When a plugin run is published, the
//!   scheduler calls [`project_published_run`], which writes the run's
//!   segment and drops the segments of the runs it supersedes. Removing a
//!   task drops its run's segment ([`remove_run_projection`]). A plugin marks
//!   timestamp fields with timeline roles in its schema.
//!
//! The states are `build_required`, `running`, `stale`, and `ready`. A
//! timeline is stale when its last rebuild did not succeed, when the indexed
//! volumes or the projection rules changed since (the file watermark: rule
//! version and the volume keys with their snapshot times), or when the
//! projected runs are not the runs there are to project.
//!
//! Projection rules.
//!
//! | Data type | Time field | tl_flag | from_app | Content |
//! |---|---|---|---|---|
//! | file | Mtime only | Modification | volume_key | full_path |
//! | plugin_event | Timestamp field with a timeline role | Role such as `login` | plugin_id | Record title |
//! | plugin_event (legacy) | timestamp | event_type | plugin_id | description |
//! | ntfs_usn | journal FILETIME | reason flags | NTFS USN + volume | historical name / MFT references |
//!
//! Skip missing and unparseable timestamps so zeroes cannot skew min/max(tl_time) or bucket counts.
//! Local times without a zone stay out of the timeline because their UTC instant is unknown. The
//! records table can sort them by wall-clock time.

use crate::core::filesystem::evidence_session::EvidenceSession;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use case_columns::timeline::{EventFields, SegmentBuilder};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::core::analysis::results::{legacy_store, record_query};
use crate::core::casework::case_ledger_volumes::{indexed_volumes, unindexed_volumes, IndexGaps};
use crate::core::common::ids::VolumeKey;
use crate::core::filesystem::tree::unreadable::UnreadableDirectories;
use crate::core::timeline::timeline_store::{
    self, BuildRecord, NewSegment, SegmentKind, TimelineMetaRow, TimelineQuery, TimelineView,
    DATA_TYPE_FILE,
};

/// Source rows between two progress reports.
const PROGRESS_EVERY: u64 = 2000;

/// Version of the projection rules, included in the file watermark. A rule change makes existing
/// timelines stale.
const PROJECTION_VERSION: &str = "v2";

/// How long a publication hook waits for the manifest's write lock.
const HOOK_BUSY_WAIT: Duration = Duration::from_secs(30);

/// Summary of a timeline rebuild.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimelineBuildSummary {
    /// `success` | `cancelled`。
    pub status: String,
    pub files_total: u64,
    pub file_rows: u64,
    pub events_total: u64,
    pub event_rows: u64,
    /// Source rows skipped for a missing or unparseable timestamp.
    pub skipped_invalid_time: u64,
    /// The directories whose files have no events.
    #[serde(skip_serializing_if = "UnreadableDirectories::is_empty")]
    pub unreadable: UnreadableDirectories,
    /// The volumes without a complete index, whose files do not all have
    /// events.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unindexed: Vec<VolumeKey>,
}

/// Timeline projection build state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TimelineStatus {
    /// No timeline has been built.
    BuildRequired,
    /// A rebuild is running.
    Running,
    /// Unprocessed data is available.
    Stale,
    /// Ready.
    Ready,
}

/// Timeline status response with state, time range, and counts.
#[derive(Debug, Clone, Serialize)]
pub struct TimelineStatusInfo {
    pub status: TimelineStatus,
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    pub record_count: u64,
    pub meta: Option<TimelineMetaRow>,
    /// The directories whose files have no events: those the volume indexes
    /// lack.
    #[serde(skip_serializing_if = "UnreadableDirectories::is_empty")]
    pub unreadable: UnreadableDirectories,
    /// The volumes of the loaded image without a complete index.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unindexed: Vec<VolumeKey>,
}

/// Progress callback with source rows processed, total source rows, and projected rows as
/// `(done, total, rows)`.
pub type ProgressSink<'a> = &'a dyn Fn(u64, u64, u64);

mod sources;
use sources::{
    file_rows_total, file_watermark, now_ms, point_insert_row, projected_runs, rfc3339_to_epoch,
    run_segment, segment_meta, unreadable_directories, visit_file_rows,
};

// ── Rebuild task ──

/// Rebuild from the persisted sources (volume indexes and plugin runs).
pub fn run_rebuild(
    case_dir: &Path,
    image_id: &str,
    cancel_flag: &CancellationToken,
    on_progress: ProgressSink<'_>,
) -> anyhow::Result<TimelineBuildSummary> {
    run_rebuild_sources(case_dir, image_id, None, cancel_flag, on_progress)
}

/// Rebuild using the loaded image as well: its NTFS change journals.
pub fn run_rebuild_with_image(
    case_dir: &Path,
    image: &Arc<EvidenceSession>,
    cancel_flag: &CancellationToken,
    on_progress: ProgressSink<'_>,
) -> anyhow::Result<TimelineBuildSummary> {
    run_rebuild_sources(case_dir, &image.id, Some(image), cancel_flag, on_progress)
}

/// What a rebuild produced before publication.
enum Built {
    Done {
        summary: TimelineBuildSummary,
        base: NewSegment,
        runs: Vec<NewSegment>,
    },
    Cancelled(TimelineBuildSummary),
}

fn run_rebuild_sources(
    case_dir: &Path,
    image_id: &str,
    image: Option<&Arc<EvidenceSession>>,
    cancel_flag: &CancellationToken,
    on_progress: ProgressSink<'_>,
) -> anyhow::Result<TimelineBuildSummary> {
    let started_ms = now_ms();
    let conn = timeline_store::open_writer(case_dir, image_id)?;
    // Rows up to here are replaced; a hook adding a run meanwhile keeps it.
    let started_seq = timeline_store::max_seq(&conn)?;
    let mut written: Vec<String> = Vec::new();
    let built = build(
        case_dir,
        image_id,
        image,
        cancel_flag,
        on_progress,
        &mut written,
    );
    let finished = |status: &str, error: Option<String>| BuildRecord {
        status: status.to_string(),
        error,
        started_ms,
        finished_ms: Some(now_ms()),
    };
    let record = |build: BuildRecord| {
        if let Err(error) = timeline_store::record_build(&conn, &build) {
            tracing::warn!("timeline rebuild: record {} build: {error:#}", build.status);
        }
    };
    match built {
        Ok(Built::Done {
            summary,
            base,
            runs,
        }) => {
            match timeline_store::publish_rebuild(
                &conn,
                started_seq,
                &base,
                &runs,
                &finished("success", None),
            ) {
                Ok(retired) => {
                    timeline_store::remove_segment_files(case_dir, image_id, &retired);
                    Ok(summary)
                }
                Err(error) => {
                    timeline_store::remove_segment_files(case_dir, image_id, &written);
                    record(finished("failed", Some(format!("{error:#}"))));
                    Err(error.context("timeline rebuild: publish"))
                }
            }
        }
        Ok(Built::Cancelled(summary)) => {
            timeline_store::remove_segment_files(case_dir, image_id, &written);
            record(finished("cancelled", None));
            Ok(summary)
        }
        Err(_) if cancel_flag.is_cancelled() => {
            timeline_store::remove_segment_files(case_dir, image_id, &written);
            record(finished("cancelled", None));
            Ok(TimelineBuildSummary {
                status: "cancelled".to_string(),
                files_total: 0,
                file_rows: 0,
                events_total: 0,
                event_rows: 0,
                skipped_invalid_time: 0,
                unreadable: UnreadableDirectories::default(),
                unindexed: Vec::new(),
            })
        }
        Err(error) => {
            timeline_store::remove_segment_files(case_dir, image_id, &written);
            record(finished("failed", Some(format!("{error:#}"))));
            Err(error)
        }
    }
}

fn build(
    case_dir: &Path,
    image_id: &str,
    image: Option<&Arc<EvidenceSession>>,
    cancel_flag: &CancellationToken,
    on_progress: ProgressSink<'_>,
    written: &mut Vec<String>,
) -> anyhow::Result<Built> {
    let volumes = indexed_volumes(case_dir, image_id)?;
    let files_total = file_rows_total(&volumes)?;
    let events_total = record_query::count_time_points(case_dir, image_id)?
        + legacy_store::count_timeline_events(case_dir, image_id)?;
    let mut summary = TimelineBuildSummary {
        status: "success".to_string(),
        files_total,
        file_rows: 0,
        events_total,
        event_rows: 0,
        skipped_invalid_time: 0,
        unreadable: unreadable_directories(&volumes)?,
        unindexed: image.map_or_else(Vec::new, |image| unindexed_volumes(image, &volumes)),
    };
    let cancelled = || cancel_flag.is_cancelled();
    let mut base = SegmentBuilder::new(segment_meta("base", image_id, ""));

    if let Some(image) = image {
        crate::core::timeline::timeline_usn::project_journals(
            image,
            &mut base,
            cancel_flag,
            &mut summary,
            on_progress,
        )?;
    }
    // The journals add to the event total as they are read.
    let mut done = summary.events_total - events_total;
    let total = files_total + summary.events_total;
    if cancelled() {
        summary.status = "cancelled".to_string();
        return Ok(Built::Cancelled(summary));
    }

    let stopped = visit_file_rows(
        &volumes,
        cancel_flag,
        |volume_key, nid, full_path, mtime, deleted| {
            done += 1;
            match rfc3339_to_epoch(mtime) {
                Some(tl_time) => {
                    base.push(&EventFields {
                        time: tl_time,
                        from_app: volume_key,
                        data_type: DATA_TYPE_FILE,
                        tl_flag: "修改",
                        tid: "",
                        deleted,
                        oid: nid,
                        content: full_path,
                        extra: "",
                    })?;
                    summary.file_rows += 1;
                }
                None => summary.skipped_invalid_time += 1,
            }
            if done.is_multiple_of(PROGRESS_EVERY) {
                on_progress(
                    done.min(total),
                    total,
                    summary.event_rows + summary.file_rows,
                );
            }
            Ok(())
        },
    )?;
    if stopped || cancelled() {
        summary.status = "cancelled".to_string();
        return Ok(Built::Cancelled(summary));
    }
    let base_rows = base.len() as u64;
    let base_file = timeline_store::write_segment(case_dir, image_id, base, &cancelled)?;
    written.extend(base_file.clone());
    let base = NewSegment {
        kind: SegmentKind::Base,
        run_id: String::new(),
        file: base_file,
        rows: base_rows,
        file_rows: summary.file_rows,
        source: file_watermark(&volumes),
    };
    on_progress(
        done.min(total),
        total,
        summary.event_rows + summary.file_rows,
    );

    // The runs are listed last, so the ones published while the base was
    // built are in.
    let mut runs = Vec::new();
    for run in projected_runs(case_dir, image_id)? {
        if cancelled() {
            summary.status = "cancelled".to_string();
            return Ok(Built::Cancelled(summary));
        }
        let (segment, skipped) = run_segment(case_dir, image_id, &run, cancel_flag)?;
        written.extend(segment.file.clone());
        done += segment.rows + skipped;
        summary.event_rows += segment.rows;
        summary.skipped_invalid_time += skipped;
        runs.push(segment);
        on_progress(
            done.min(total),
            total,
            summary.event_rows + summary.file_rows,
        );
    }
    Ok(Built::Done {
        summary,
        base,
        runs,
    })
}

// ── Incremental projection on plugin run publication ──

/// Writes the segment of the published run `run_id` and names it in the
/// manifest, dropping the segments of the runs it supersedes. Applies only
/// to a timeline that has been built; before that the first rebuild projects
/// the run. Returns the number of projected points.
pub fn project_published_run(
    case_dir: &Path,
    image_id: &str,
    run_id: &str,
    superseded: &[String],
) -> anyhow::Result<u64> {
    let Some((published_at, points)) = record_query::run_time_points(case_dir, image_id, run_id)?
    else {
        return Ok(0);
    };
    let Some(conn) = timeline_store::open_existing(case_dir, image_id, HOOK_BUSY_WAIT)? else {
        // An unbuilt timeline is left for the full rebuild.
        return Ok(0);
    };
    if timeline_store::load_manifest(&conn)?.base().is_none() {
        return Ok(0);
    }
    let mut builder = SegmentBuilder::new(segment_meta("run", image_id, run_id));
    for point in &points {
        builder.push(&point_insert_row(point).fields())?;
    }
    let rows = builder.len() as u64;
    let file = timeline_store::write_segment(case_dir, image_id, builder, &|| false)?;
    let segment = NewSegment {
        kind: SegmentKind::Run,
        run_id: run_id.to_string(),
        file: file.clone(),
        rows,
        file_rows: 0,
        source: published_at,
    };
    match timeline_store::publish_run(&conn, &segment, superseded) {
        Ok(Some(retired)) => {
            timeline_store::remove_segment_files(case_dir, image_id, &retired);
            Ok(rows)
        }
        Ok(None) => {
            timeline_store::remove_segment_files(case_dir, image_id, file.as_slice());
            Ok(0)
        }
        Err(error) => {
            timeline_store::remove_segment_files(case_dir, image_id, file.as_slice());
            Err(error)
        }
    }
}

/// Drops the segment of a removed run.
pub fn remove_run_projection(case_dir: &Path, image_id: &str, run_id: &str) -> anyhow::Result<()> {
    let Some(conn) = timeline_store::open_existing(case_dir, image_id, HOOK_BUSY_WAIT)? else {
        return Ok(());
    };
    let retired = timeline_store::remove_runs(&conn, &[run_id.to_owned()])?;
    timeline_store::remove_segment_files(case_dir, image_id, &retired);
    Ok(())
}

// ── Build states ──

/// The volumes and directories whose files are missing from what `query`
/// selects, because the volume indexes lack them.
pub fn gaps_for_query(
    case_dir: &Path,
    image: &EvidenceSession,
    query: &TimelineQuery,
) -> anyhow::Result<IndexGaps> {
    let mut volumes = indexed_volumes(case_dir, &image.id)?;
    let mut unindexed = unindexed_volumes(image, &volumes);
    unindexed.retain(|volume| query.keeps_group(volume, DATA_TYPE_FILE));
    volumes.retain(|volume| query.keeps_group(&volume.volume_key, DATA_TYPE_FILE));
    Ok(IndexGaps {
        unindexed,
        unreadable: unreadable_directories(&volumes)?,
    })
}

/// Compute the evidence timeline's state. The command layer supplies `running_in_process` from
/// `state.timeline_builds`. A missing timeline does not create a manifest.
pub fn compute_status(
    case_dir: &Path,
    image_id: &str,
    running_in_process: bool,
) -> anyhow::Result<TimelineStatusInfo> {
    let Some(view) = TimelineView::open(case_dir, image_id)? else {
        return Ok(TimelineStatusInfo {
            status: if running_in_process {
                TimelineStatus::Running
            } else {
                TimelineStatus::BuildRequired
            },
            start_time: None,
            end_time: None,
            record_count: 0,
            meta: None,
            unreadable: UnreadableDirectories::default(),
            unindexed: Vec::new(),
        });
    };
    // Without its sources a timeline counts as stale.
    let (file_current, unreadable) = indexed_volumes(case_dir, image_id)
        .and_then(|volumes| Ok((file_watermark(&volumes), unreadable_directories(&volumes)?)))
        .unwrap_or_else(|error| {
            tracing::warn!("timeline: read the volume indexes of {image_id}: {error:#}");
            Default::default()
        });
    let manifest = view.manifest();
    let status = if running_in_process {
        TimelineStatus::Running
    } else {
        match (manifest.base(), &manifest.build) {
            (_, Some(build)) if build.status != "success" => TimelineStatus::Stale,
            (None, _) => TimelineStatus::BuildRequired,
            (Some(base), _) => {
                let runs_current: BTreeSet<String> = projected_runs(case_dir, image_id)
                    .map(|runs| runs.into_iter().map(|run| run.run_id).collect())
                    .unwrap_or_default();
                let runs_served: BTreeSet<String> =
                    manifest.runs().map(|run| run.run_id.clone()).collect();
                if file_current == base.source && runs_current == runs_served {
                    TimelineStatus::Ready
                } else {
                    TimelineStatus::Stale
                }
            }
        }
    };
    let (start_time, end_time) = view
        .time_range()?
        .map(|(min, max)| (Some(min), Some(max)))
        .unwrap_or((None, None));
    let record_count = view.record_count();
    let file_rows = manifest.base().map_or(0, |base| base.file_rows);
    let meta = manifest.build.as_ref().map(|build| TimelineMetaRow {
        status: build.status.clone(),
        error: build.error.clone(),
        started_ms: build.started_ms,
        finished_ms: build.finished_ms,
        file_rows,
        event_rows: record_count.saturating_sub(file_rows),
        source_file_watermark: manifest
            .base()
            .map(|base| base.source.clone())
            .unwrap_or_default(),
        source_event_watermark: manifest
            .runs()
            .map(|run| run.source.clone())
            .max()
            .unwrap_or_default(),
    });
    Ok(TimelineStatusInfo {
        status,
        start_time,
        end_time,
        record_count,
        meta,
        unreadable,
        unindexed: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
