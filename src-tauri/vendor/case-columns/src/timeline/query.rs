//! Queries over a list of segments read as one timeline, ordered by
//! (time, segment, row).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::ops::ControlFlow;

use super::reader::class_type;
use super::Segment;
use crate::civil::{BucketCounter, BucketUnit};
use crate::columns::Times;
use crate::error::ColumnError;
use crate::packed::scan_rows;
use crate::split::Split;
use crate::text::{MatchState, TextMatcher};

/// Accepts the events of a (`from_app`, `data_type`) pair.
pub type GroupRule<'a> = &'a dyn Fn(&str, i32) -> bool;

/// What a query keeps.
#[derive(Clone, Copy, Default)]
pub struct Filter<'a> {
    /// Inclusive bounds in Unix seconds.
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// Keeps the events of the pairs it accepts; `None` keeps every pair.
    pub groups: Option<GroupRule<'a>>,
    /// Keeps the events whose content contains the needle.
    pub text: Option<&'a TextMatcher>,
    pub include_deleted: bool,
}

/// The rows of one segment a filter keeps, ascending.
enum Kept {
    Range(u32, u32),
    Rows(Vec<u32>),
}

impl Kept {
    fn len(&self) -> usize {
        match self {
            Self::Range(low, high) => (high - low) as usize,
            Self::Rows(rows) => rows.len(),
        }
    }

    fn row(&self, index: usize) -> Option<u32> {
        match self {
            Self::Range(low, high) => {
                let row = low.checked_add(u32::try_from(index).ok()?)?;
                (row < *high).then_some(row)
            }
            Self::Rows(rows) => rows.get(index).copied(),
        }
    }
}

/// What a filter keeps of a list of segments.
pub struct Selection<'s> {
    segments: Vec<&'s Segment>,
    kept: Vec<Kept>,
}

/// Where a search for `matcher` stands after each directory of `content`, so
/// that every row only continues over its own name.
fn prefix_states(
    content: &Split<'_>,
    matcher: &TextMatcher,
) -> Result<Vec<MatchState>, ColumnError> {
    let prefixes = content.prefixes;
    let states = scan_rows(
        0..prefixes.count()?,
        || prefixes.reader(),
        |reader, range| {
            range
                .map(|prefix| {
                    let bytes = reader.bytes(prefix, "content prefix")?;
                    Ok(matcher.feed(matcher.start(), bytes))
                })
                .collect::<Result<Vec<_>, ColumnError>>()
        },
    )?;
    Ok(states.concat())
}

fn keep(segment: &Segment, filter: &Filter<'_>) -> Result<Kept, ColumnError> {
    let columns = segment.columns()?;
    let rows = segment.row_count() as usize;
    let low = filter.start.map_or(0, |start| {
        columns.time.partition_point(0, rows, |time| time < start)
    });
    let high = filter.end.map_or(rows, |end| {
        columns.time.partition_point(low, rows, |time| time <= end)
    });
    let allowed: Option<Vec<bool>> = match filter.groups {
        Some(accept) => Some(
            (0..columns.class_apps.len())
                .map(|class| {
                    let app = columns.class_apps.get(class, "class source")?;
                    Ok(accept(app, class_type(&columns, class)?))
                })
                .collect::<Result<_, ColumnError>>()?,
        ),
        None => None,
    };
    let every_class = allowed
        .as_ref()
        .is_none_or(|allowed| allowed.iter().all(|&kept| kept));
    let deleted_from = columns.deleted.lower_bound(low as u64);
    let deleted_inside = columns
        .deleted
        .get(deleted_from)
        .is_some_and(|row| row < high as u64);
    let skip_deleted = !filter.include_deleted && deleted_inside;
    if every_class && !skip_deleted && filter.text.is_none() {
        return Ok(Kept::Range(low as u32, high as u32));
    }
    let states = match filter.text {
        Some(matcher) => prefix_states(&columns.content, matcher)?,
        None => Vec::new(),
    };
    let text = filter.text.map(|matcher| (matcher, states.as_slice()));
    let kept = scan_rows(
        low..high,
        || columns.content.suffixes.reader(),
        |names, rows| {
            let mut next_deleted = columns.deleted.lower_bound(rows.start as u64);
            let mut kept = Vec::new();
            for row in rows {
                if skip_deleted {
                    while columns
                        .deleted
                        .get(next_deleted)
                        .is_some_and(|deleted| deleted < row as u64)
                    {
                        next_deleted += 1;
                    }
                    if columns.deleted.get(next_deleted) == Some(row as u64) {
                        continue;
                    }
                }
                if let Some(allowed) = &allowed {
                    let class = columns.class.get(row).unwrap_or(u64::MAX);
                    if !usize::try_from(class)
                        .ok()
                        .and_then(|class| allowed.get(class))
                        .copied()
                        .unwrap_or(false)
                    {
                        continue;
                    }
                }
                if let Some((matcher, states)) = text {
                    let directory = columns
                        .content
                        .prefix
                        .get(row)
                        .and_then(|prefix| states.get(usize::try_from(prefix).ok()?))
                        .ok_or_else(|| {
                            ColumnError::corrupt(format!("content {row} names no prefix"))
                        })?;
                    let name = names.bytes(row, "content")?;
                    if !TextMatcher::is_found(matcher.feed(*directory, name)) {
                        continue;
                    }
                }
                kept.push(row as u32);
            }
            Ok::<_, ColumnError>(kept)
        },
    )?;
    Ok(Kept::Rows(kept.concat()))
}

impl<'s> Selection<'s> {
    /// What `filter` keeps of `segments`, in the order given: on equal times,
    /// rows of an earlier segment come first.
    pub fn new(segments: &[&'s Segment], filter: &Filter<'_>) -> Result<Self, ColumnError> {
        let kept = segments
            .iter()
            .map(|segment| keep(segment, filter))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            segments: segments.to_vec(),
            kept,
        })
    }

    /// How many rows the filter kept.
    pub fn total(&self) -> u64 {
        self.kept.iter().map(|kept| kept.len() as u64).sum()
    }

    fn times(&self) -> Result<Vec<Times<'s>>, ColumnError> {
        self.segments
            .iter()
            .map(|&segment| segment.columns().map(|columns| columns.time))
            .collect()
    }

    fn time_of(
        times: &[Times<'_>],
        kept: &Kept,
        segment: usize,
        index: usize,
    ) -> Result<i64, ColumnError> {
        kept.row(index)
            .and_then(|row| times.get(segment)?.get(row as usize))
            .ok_or_else(|| ColumnError::corrupt("kept row out of range"))
    }

    /// Kept rows of `segment` with a time below (`inclusive` false) or at
    /// most (`inclusive` true) `time`.
    fn count_before(
        &self,
        times: &[Times<'_>],
        segment: usize,
        time: i64,
        inclusive: bool,
    ) -> usize {
        let kept = &self.kept[segment];
        let (mut low, mut high) = (0, kept.len());
        while low < high {
            let middle = low + (high - low) / 2;
            let value = Self::time_of(times, kept, segment, middle).unwrap_or(i64::MAX);
            let before = if inclusive {
                value <= time
            } else {
                value < time
            };
            if before {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    /// For each segment, the index of its first kept row at or after
    /// position `start` of the merged order.
    fn cursors_at(&self, times: &[Times<'_>], start: u64) -> Result<Vec<usize>, ColumnError> {
        if self.kept.len() == 1 {
            return Ok(vec![start as usize]);
        }
        // The time of the row at `start`: the least time with more than
        // `start` kept rows at or before it.
        let mut bounds: Option<(i64, i64)> = None;
        for (segment, kept) in self.kept.iter().enumerate() {
            if kept.len() == 0 {
                continue;
            }
            let first = Self::time_of(times, kept, segment, 0)?;
            let last = Self::time_of(times, kept, segment, kept.len() - 1)?;
            bounds = Some(match bounds {
                Some((low, high)) => (low.min(first), high.max(last)),
                None => (first, last),
            });
        }
        let (mut low, mut high) = bounds.ok_or_else(|| ColumnError::corrupt("nothing kept"))?;
        let at_most = |time: i64| -> u64 {
            (0..self.kept.len())
                .map(|segment| self.count_before(times, segment, time, true) as u64)
                .sum()
        };
        while low < high {
            let middle = (i128::from(low) + (i128::from(high) - i128::from(low)) / 2) as i64;
            if at_most(middle) > start {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        let time = low;
        let below: u64 = (0..self.kept.len())
            .map(|segment| self.count_before(times, segment, time, false) as u64)
            .sum();
        // Rows at `time` come in segment order; `rank` of them precede `start`.
        let mut rank = Some(start - below);
        let mut cursors = Vec::with_capacity(self.kept.len());
        for segment in 0..self.kept.len() {
            let first = self.count_before(times, segment, time, false);
            let after = self.count_before(times, segment, time, true);
            cursors.push(match rank {
                None => first,
                Some(left) if left < (after - first) as u64 => {
                    rank = None;
                    first + left as usize
                }
                Some(left) => {
                    rank = Some(left - (after - first) as u64);
                    after
                }
            });
        }
        Ok(cursors)
    }

    /// Positions `start .. start + count` of the merged order, ascending,
    /// as (segment index, row).
    pub fn window(&self, start: u64, count: u64) -> Result<Vec<(usize, u32)>, ColumnError> {
        let total = self.total();
        if start >= total || count == 0 {
            return Ok(Vec::new());
        }
        let wanted = (total - start).min(count) as usize;
        let times = self.times()?;
        let mut cursors = self.cursors_at(&times, start)?;
        let mut rows = Vec::with_capacity(wanted);
        while rows.len() < wanted {
            let mut best: Option<(i64, usize)> = None;
            for (segment, kept) in self.kept.iter().enumerate() {
                if cursors[segment] < kept.len() {
                    let time = Self::time_of(&times, kept, segment, cursors[segment])?;
                    if best.is_none_or(|(best_time, _)| time < best_time) {
                        best = Some((time, segment));
                    }
                }
            }
            let (_, segment) = best.ok_or_else(|| ColumnError::corrupt("kept rows ran out"))?;
            let row = self.kept[segment]
                .row(cursors[segment])
                .ok_or_else(|| ColumnError::corrupt("kept row out of range"))?;
            rows.push((segment, row));
            cursors[segment] += 1;
        }
        Ok(rows)
    }

    /// One page: `limit` rows after skipping `skip`, in ascending or
    /// descending merged order.
    pub fn page(
        &self,
        skip: u64,
        limit: u64,
        ascending: bool,
    ) -> Result<Vec<(usize, u32)>, ColumnError> {
        if ascending {
            return self.window(skip, limit);
        }
        let total = self.total();
        if skip >= total {
            return Ok(Vec::new());
        }
        let end = total - skip;
        let start = end.saturating_sub(limit);
        let mut rows = self.window(start, end - start)?;
        rows.reverse();
        Ok(rows)
    }

    /// Hands every kept row to `visit` in merged order, until it breaks.
    pub fn visit(
        &self,
        ascending: bool,
        visit: &mut dyn FnMut(usize, u32) -> Result<ControlFlow<()>, ColumnError>,
    ) -> Result<(), ColumnError> {
        let times = self.times()?;
        let segments = self.kept.len();
        if ascending {
            let mut heap = BinaryHeap::new();
            for (segment, kept) in self.kept.iter().enumerate() {
                if kept.len() > 0 {
                    heap.push(Reverse((
                        Self::time_of(&times, kept, segment, 0)?,
                        segment,
                        0usize,
                    )));
                }
            }
            while let Some(Reverse((_, segment, index))) = heap.pop() {
                let kept = &self.kept[segment];
                let row = kept
                    .row(index)
                    .ok_or_else(|| ColumnError::corrupt("kept row out of range"))?;
                if visit(segment, row)?.is_break() {
                    return Ok(());
                }
                if index + 1 < kept.len() {
                    heap.push(Reverse((
                        Self::time_of(&times, kept, segment, index + 1)?,
                        segment,
                        index + 1,
                    )));
                }
            }
        } else {
            let mut heap = BinaryHeap::with_capacity(segments);
            for (segment, kept) in self.kept.iter().enumerate() {
                if let Some(last) = kept.len().checked_sub(1) {
                    heap.push((Self::time_of(&times, kept, segment, last)?, segment, last));
                }
            }
            while let Some((_, segment, index)) = heap.pop() {
                let kept = &self.kept[segment];
                let row = kept
                    .row(index)
                    .ok_or_else(|| ColumnError::corrupt("kept row out of range"))?;
                if visit(segment, row)?.is_break() {
                    return Ok(());
                }
                if let Some(previous) = index.checked_sub(1) {
                    heap.push((
                        Self::time_of(&times, kept, segment, previous)?,
                        segment,
                        previous,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Kept rows per time bucket, by bucket key; times without a key are
    /// left out.
    pub fn buckets(
        &self,
        unit: BucketUnit,
        offset_hours: i32,
    ) -> Result<Vec<(String, u64)>, ColumnError> {
        let times = self.times()?;
        let mut totals = BTreeMap::new();
        for (segment, kept) in self.kept.iter().enumerate() {
            let parts = scan_rows(
                0..kept.len(),
                || (),
                |(), rows| {
                    let mut counter = BucketCounter::new(unit, offset_hours);
                    for index in rows {
                        counter.add(Self::time_of(&times, kept, segment, index)?);
                    }
                    let mut part = BTreeMap::new();
                    counter.finish_into(&mut part);
                    Ok::<_, ColumnError>(part)
                },
            )?;
            for (key, count) in parts.into_iter().flatten() {
                *totals.entry(key).or_insert(0u64) += count;
            }
        }
        Ok(totals.into_iter().collect())
    }
}

/// Rows per (`from_app`, `data_type`) over all segments, ordered by
/// `from_app` bytes, then data type.
pub fn group_counts(segments: &[&Segment]) -> Result<Vec<(String, i32, u64)>, ColumnError> {
    let mut totals: BTreeMap<(String, i32), u64> = BTreeMap::new();
    for segment in segments {
        for class in segment.classes()? {
            *totals.entry((class.from_app, class.data_type)).or_default() += class.rows;
        }
    }
    Ok(totals
        .into_iter()
        .filter(|(_, rows)| *rows > 0)
        .map(|((from_app, data_type), rows)| (from_app, data_type, rows))
        .collect())
}

/// The earliest and latest time over all segments.
pub fn time_range(segments: &[&Segment]) -> Result<Option<(i64, i64)>, ColumnError> {
    let mut range: Option<(i64, i64)> = None;
    for segment in segments {
        let Some(last) = segment.row_count().checked_sub(1) else {
            continue;
        };
        let (first, last) = (segment.time(0)?, segment.time(last)?);
        range = Some(match range {
            Some((low, high)) => (low.min(first), high.max(last)),
            None => (first, last),
        });
    }
    Ok(range)
}
