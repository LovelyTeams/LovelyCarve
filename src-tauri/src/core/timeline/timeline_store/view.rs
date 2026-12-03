//! Reading a timeline: the segments its manifest names, opened, and every
//! query of the timeline commands answered from them.

use std::ops::ControlFlow;
use std::path::Path;

use anyhow::Context;
use case_columns::timeline::{
    group_counts, time_range, Event, Filter, Segment, SegmentView, Selection,
};
use case_columns::TextMatcher;

use super::manifest::{self, Manifest, SegmentRecord};
use super::{
    data_type_name, open_reader, TimelineBucket, TimelineDataPage, TimelinePageQuery,
    TimelineQuery, TimelineRow, TimelineTypeGroup, TimelineTypeInfo,
};
use crate::core::casework::case_paths;

/// The segments that serve an evidence's timeline, opened, in manifest
/// order.
pub struct TimelineView {
    manifest: Manifest,
    /// Segments with a file, with their manifest `seq`.
    segments: Vec<(i64, Segment)>,
}

/// How a [`TimelineQuery`] selects events, in the terms of a segment
/// [`Filter`].
struct Criteria {
    matcher: Option<TextMatcher>,
    query: TimelineQuery,
}

impl Criteria {
    fn of(query: &TimelineQuery) -> Self {
        Self {
            matcher: query
                .text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .and_then(TextMatcher::new),
            query: query.clone(),
        }
    }

    /// Whether the events of (`from_app`, `data_type`) are kept: by the pairs
    /// when there are any, otherwise by the application and type lists.
    fn keeps_group(&self, from_app: &str, data_type: i32) -> bool {
        let query = &self.query;
        if !query.pairs.is_empty() {
            return query
                .pairs
                .iter()
                .any(|pair| pair.from_app == from_app && pair.data_type == data_type);
        }
        (query.from_apps.is_empty() || query.from_apps.iter().any(|app| app == from_app))
            && (query.data_types.is_empty() || query.data_types.contains(&data_type))
    }

    fn filters_groups(&self) -> bool {
        let query = &self.query;
        !query.pairs.is_empty() || !query.from_apps.is_empty() || !query.data_types.is_empty()
    }
}

impl TimelineView {
    /// Opens the timeline of an evidence; `None` when it has none.
    pub fn open(case_dir: &Path, image_id: &str) -> anyhow::Result<Option<Self>> {
        let Some(conn) = open_reader(case_dir, image_id)? else {
            return Ok(None);
        };
        let manifest = manifest::load(&conn)?;
        drop(conn);
        Self::from_manifest(case_dir, image_id, manifest).map(Some)
    }

    pub(crate) fn from_manifest(
        case_dir: &Path,
        image_id: &str,
        manifest: Manifest,
    ) -> anyhow::Result<Self> {
        let directory = case_paths::timeline_dir(case_dir, image_id);
        let mut segments = Vec::new();
        for record in &manifest.segments {
            let Some(file) = &record.file else {
                continue;
            };
            let path = directory.join(file);
            let segment = Segment::open(&path)
                .with_context(|| format!("open timeline segment {}", path.display()))?;
            segments.push((record.seq, segment));
        }
        Ok(Self { manifest, segments })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The base segment's manifest row.
    pub fn base(&self) -> Option<&SegmentRecord> {
        self.manifest.base()
    }

    fn refs(&self) -> Vec<&Segment> {
        self.segments.iter().map(|(_, segment)| segment).collect()
    }

    /// Every event being served.
    pub fn record_count(&self) -> u64 {
        self.segments
            .iter()
            .map(|(_, segment)| u64::from(segment.row_count()))
            .sum()
    }

    /// `min/max(tl_time)` over every event; `None` without events.
    pub fn time_range(&self) -> anyhow::Result<Option<(i64, i64)>> {
        Ok(time_range(&self.refs())?)
    }

    /// Events per (from_app, type), deleted ones included, ordered by
    /// application, then type.
    pub fn types(&self) -> anyhow::Result<Vec<TimelineTypeGroup>> {
        let mut groups: Vec<TimelineTypeGroup> = Vec::new();
        for (from_app, data_type, count) in group_counts(&self.refs())? {
            let info = TimelineTypeInfo {
                data_type,
                data_type_name: data_type_name(data_type),
                count,
            };
            match groups.last_mut() {
                Some(group) if group.from_app == from_app => group.types.push(info),
                _ => groups.push(TimelineTypeGroup {
                    from_app,
                    types: vec![info],
                }),
            }
        }
        Ok(groups)
    }

    fn select(&self, criteria: &Criteria) -> anyhow::Result<Selection<'_>> {
        let groups = |from_app: &str, data_type: i32| criteria.keeps_group(from_app, data_type);
        let filter = Filter {
            start: criteria.query.start,
            end: criteria.query.end,
            groups: criteria
                .filters_groups()
                .then_some(&groups as &dyn Fn(&str, i32) -> bool),
            text: criteria.matcher.as_ref(),
            include_deleted: criteria.query.show_delete,
        };
        Ok(Selection::new(&self.refs(), &filter)?)
    }

    /// Time buckets of the events `query` keeps, by key; `limit`/`offset`
    /// page the bucket list.
    pub fn count_buckets(
        &self,
        query: &TimelineQuery,
        limit: Option<u64>,
        offset: u64,
    ) -> anyhow::Result<Vec<TimelineBucket>> {
        let selection = self.select(&Criteria::of(query))?;
        let buckets = selection.buckets(query.time_unit.bucket_unit(), query.time_zone_hours)?;
        let skip = usize::try_from(offset).unwrap_or(usize::MAX);
        let take = limit.map_or(usize::MAX, |limit| {
            usize::try_from(limit).unwrap_or(usize::MAX)
        });
        Ok(buckets
            .into_iter()
            .skip(skip)
            .take(take)
            .map(|(date_str, count)| TimelineBucket { date_str, count })
            .collect())
    }

    /// A view of every segment, which keeps the text blocks it decoded.
    fn views(&self) -> anyhow::Result<Vec<SegmentView<'_>>> {
        Ok(self
            .segments
            .iter()
            .map(|(_, segment)| segment.view())
            .collect::<Result<_, _>>()?)
    }

    fn row(
        &self,
        views: &[SegmentView<'_>],
        eid: &str,
        segment: usize,
        row: u32,
    ) -> anyhow::Result<TimelineRow> {
        let view = views.get(segment).context("timeline segment vanished")?;
        self.row_of(eid, segment, row, view.event(row)?)
    }

    fn row_of(
        &self,
        eid: &str,
        segment: usize,
        row: u32,
        event: Event,
    ) -> anyhow::Result<TimelineRow> {
        let (seq, _) = self
            .segments
            .get(segment)
            .context("timeline segment vanished")?;
        Ok(TimelineRow {
            id: (seq << 32) | i64::from(row),
            oid: event.oid,
            tid: event.tid,
            eid: eid.to_string(),
            deleted: event.deleted,
            tl_time: event.time,
            from_app: event.from_app,
            data_type: event.data_type,
            tl_flag: event.tl_flag,
            content: event.content,
            extra: event.extra,
        })
    }

    /// One page of the events `page_query` keeps, newest first unless it
    /// asks for ascending order, and how many it keeps in all.
    pub fn page(
        &self,
        eid: &str,
        page_query: &TimelinePageQuery,
    ) -> anyhow::Result<TimelineDataPage> {
        let selection = self.select(&Criteria::of(&page_query.query))?;
        let views = self.views()?;
        let items = selection
            .page(page_query.skip, page_query.limit, page_query.ascending)?
            .into_iter()
            .map(|(segment, row)| self.row(&views, eid, segment, row))
            .collect::<anyhow::Result<_>>()?;
        Ok(TimelineDataPage {
            items,
            total: selection.total(),
        })
    }

    /// Hands every event `query` keeps to `on_row`, oldest first.
    pub fn export_rows(
        &self,
        eid: &str,
        query: &TimelineQuery,
        mut on_row: impl FnMut(&TimelineRow) -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        let selection = self.select(&Criteria::of(query))?;
        let views = self.views()?;
        let mut yielded = 0u64;
        let mut failure = None;
        selection.visit(true, &mut |segment, row| {
            let outcome = self
                .row(&views, eid, segment, row)
                .and_then(|timeline_row| on_row(&timeline_row));
            match outcome {
                Ok(()) => {
                    yielded += 1;
                    Ok(ControlFlow::Continue(()))
                }
                Err(error) => {
                    failure = Some(error);
                    Ok(ControlFlow::Break(()))
                }
            }
        })?;
        match failure {
            Some(error) => Err(error),
            None => Ok(yielded),
        }
    }
}
