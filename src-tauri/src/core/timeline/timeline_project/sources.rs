//! Reading what the timeline projects: the file rows of the volume indexes,
//! the plugin runs and their timeline points, and the watermarks that tell
//! whether a timeline is current.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::path::Path;

use case_columns::timeline::SegmentBuilder;
use tokio_util::sync::CancellationToken;

use super::PROJECTION_VERSION;
use crate::core::casework::case_ledger_volumes::IndexedVolume;
use crate::core::timeline::timeline_store::{
    self, NewSegment, SegmentKind, TimelineInsertRow, DATA_TYPE_PLUGIN_EVENT,
};
use crate::core::{
    analysis::results::{
        legacy_store,
        record_query::{self, TimePointSource},
    },
    catalog::volume_index,
    filesystem::tree::unreadable::UnreadableDirectories,
};

/// Parse RFC 3339 to Unix seconds, or return `None` on invalid input.
pub(super) fn rfc3339_to_epoch(value: Option<&str>) -> Option<i64> {
    let value = value?;
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|parsed| parsed.timestamp())
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// File watermark: projection schema version followed by the volume key and original snapshot time
/// for each indexed volume. Adding, removing, or rebuilding volumes changes it.
pub(super) fn file_watermark(volumes: &[IndexedVolume]) -> String {
    let parts: Vec<String> = volumes
        .iter()
        .map(|volume| format!("{}@{}", volume.volume_key, volume.built_at))
        .collect();
    format!("{PROJECTION_VERSION}:{}", parts.join(","))
}

pub(super) fn file_rows_total(volumes: &[IndexedVolume]) -> anyhow::Result<u64> {
    let mut total = 0u64;
    for volume in volumes {
        let index = volume_index::open(&volume.index)?;
        total += volume_index::row_count(&index);
    }
    Ok(total)
}

/// The directories whose files the indexes of `volumes` lack.
pub(super) fn unreadable_directories(
    volumes: &[IndexedVolume],
) -> anyhow::Result<UnreadableDirectories> {
    let mut unreadable = UnreadableDirectories::default();
    for volume in volumes {
        let index = volume_index::open(&volume.index)?;
        unreadable.extend(volume_index::unreadable(&index, None)?);
    }
    Ok(unreadable)
}

/// Hands every row of every volume's index to `visit`, as volume key, node
/// id, path, modification time and whether it is deleted. Stops, and returns
/// `true`, once `cancel` is set.
pub(super) fn visit_file_rows(
    volumes: &[IndexedVolume],
    cancel: &CancellationToken,
    mut visit: impl FnMut(&str, &str, &str, Option<&str>, bool) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    for volume in volumes {
        let index = volume_index::open(&volume.index)?;
        let flow = volume_index::visit_rows(&index, &mut |row| {
            if cancel.is_cancelled() {
                return Ok(ControlFlow::Break(()));
            }
            visit(
                &volume.volume_key,
                row.nid,
                row.path,
                row.modified,
                row.deleted,
            )?;
            Ok(ControlFlow::Continue(()))
        })?;
        if flow.is_break() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn event_insert_row(
    event: &legacy_store::StoredTimelineEventSource,
) -> Option<TimelineInsertRow> {
    let tl_time = rfc3339_to_epoch(Some(event.timestamp.as_str()))?;
    Some(TimelineInsertRow {
        oid: event.event_id.clone(),
        tid: event.run_id.clone(),
        deleted: false,
        tl_time,
        from_app: event.plugin_id.clone(),
        data_type: DATA_TYPE_PLUGIN_EVENT,
        tl_flag: event.event_type.clone(),
        content: event.description.clone(),
        extra: String::new(),
    })
}

/// One timeline point of a plugin record. `extra` names the record, so the
/// timeline can open it.
pub(super) fn point_insert_row(point: &TimePointSource) -> TimelineInsertRow {
    TimelineInsertRow {
        oid: format!("{}:{}", point.record_id, point.field),
        tid: point.run_id.clone(),
        deleted: false,
        tl_time: point.epoch_us.div_euclid(1_000_000),
        from_app: point.plugin_id.clone(),
        data_type: DATA_TYPE_PLUGIN_EVENT,
        tl_flag: point.role.clone(),
        content: point.title.clone(),
        extra: serde_json::json!({
            "recordId": point.record_id.to_string(),
            "recordType": point.record_type,
            "field": point.field,
        })
        .to_string(),
    }
}

/// Where a projected plugin run's points come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunSource {
    Records,
    Legacy,
}

/// A plugin run the timeline projects.
pub(super) struct ProjectedRun {
    pub(super) run_id: String,
    /// Publication (records) or completion (legacy) time.
    pub(super) published_at: String,
    pub(super) source: RunSource,
}

/// The runs there are to project: the published runs of `records.db` and
/// the legacy runs, each once.
pub(super) fn projected_runs(case_dir: &Path, image_id: &str) -> anyhow::Result<Vec<ProjectedRun>> {
    let mut runs: Vec<ProjectedRun> = record_query::published_run_times(case_dir, image_id)?
        .into_iter()
        .map(|(run_id, published_at)| ProjectedRun {
            run_id,
            published_at,
            source: RunSource::Records,
        })
        .collect();
    let known: BTreeSet<String> = runs.iter().map(|run| run.run_id.clone()).collect();
    runs.extend(
        legacy_store::run_times(case_dir, image_id)?
            .into_iter()
            .filter(|(run_id, _)| !known.contains(run_id))
            .map(|(run_id, published_at)| ProjectedRun {
                run_id,
                published_at,
                source: RunSource::Legacy,
            }),
    );
    Ok(runs)
}

pub(super) fn segment_meta(kind: &str, image_id: &str, run_id: &str) -> Vec<u8> {
    serde_json::json!({
        "kind": kind,
        "imageId": image_id,
        "runId": run_id,
        "projection": PROJECTION_VERSION,
        "builtMs": now_ms(),
    })
    .to_string()
    .into_bytes()
}

/// Writes the segment of one plugin run (no file when it has no points)
/// and returns it with the number of source events skipped for their time.
pub(super) fn run_segment(
    case_dir: &Path,
    image_id: &str,
    run: &ProjectedRun,
    cancel: &CancellationToken,
) -> anyhow::Result<(NewSegment, u64)> {
    let mut builder = SegmentBuilder::new(segment_meta("run", image_id, &run.run_id));
    let mut skipped = 0u64;
    match run.source {
        RunSource::Records => {
            let points = record_query::run_time_points(case_dir, image_id, &run.run_id)?
                .map(|(_, points)| points)
                .unwrap_or_default();
            for point in &points {
                builder.push(&point_insert_row(point).fields())?;
            }
        }
        RunSource::Legacy => {
            for event in legacy_store::run_timeline_events(case_dir, image_id, &run.run_id)? {
                match event_insert_row(&event) {
                    Some(row) => builder.push(&row.fields())?,
                    None => skipped += 1,
                }
            }
        }
    }
    let rows = builder.len() as u64;
    let file =
        timeline_store::write_segment(case_dir, image_id, builder, &|| cancel.is_cancelled())?;
    Ok((
        NewSegment {
            kind: SegmentKind::Run,
            run_id: run.run_id.clone(),
            file,
            rows,
            file_rows: 0,
            source: run.published_at.clone(),
        },
        skipped,
    ))
}
