//! Ordering selected rows and cutting pages out of the order.
//!
//! Every order ends the same way: rows equal in the sort key go by node id,
//! ascending whatever the direction, and rows equal in that too by row
//! number. An order is therefore total, and a page is the same rows however
//! it is asked for.

use std::borrow::Cow;
use std::cmp::Ordering;

use rayon::prelude::*;

use super::super::sections::typed;
use super::super::VolumeIndex;
use super::TimeSource;
use crate::entry::{EntryKind, TimeField};
use crate::error::IndexError;
use crate::format::{flag, TIME_NONE, TIME_UNPARSED};
use crate::strings::StrSection;
use crate::timestamp::{self, ColumnRule, Fraction, Suffix};

/// What rows are ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    /// Kind, then natural name: the order of a listing nobody sorted. It
    /// has no descending form.
    KindThenName,
    /// Directories, files, symlinks, unallocated rows.
    Kind,
    /// Natural name order.
    Name,
    /// The bytes of the name: how paths made of the name alone compare.
    NameBytes,
    /// Lowercase extension; rows without one first.
    Extension,
    Size,
    /// The timestamp's text; rows without one, or with empty text, first.
    Time(TimeSource),
    /// Link target text; rows without one first.
    LinkTarget,
    /// Rows without an inode number first.
    Inode,
    /// The row's path within the volume, by bytes.
    Path,
    /// Live rows first.
    Deleted,
}

/// An order of rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    /// Reverses the key. Ties still go by ascending node id.
    pub descending: bool,
    /// Directories before every other row, whatever the key and direction.
    pub directories_first: bool,
}

/// A row with the part of its sort key that fits a number.
#[derive(Clone, Copy)]
struct Keyed {
    /// 0 for a directory under `directories_first`, else 1.
    group: u8,
    key: u64,
    row: u32,
}

/// How a timestamp key compares.
enum TimeMode {
    /// The column's values order as their texts do.
    Nanos,
    /// Texts order by second; within one second the texts are compared.
    Seconds,
    /// Some text has no second to order by: every text is compared.
    Text,
}

struct TimeOrder<'a> {
    first: (&'a [i64], TimeField),
    second: Option<(&'a [i64], TimeField)>,
    mode: TimeMode,
}

/// A sort resolved against one index.
struct Order<'a> {
    index: &'a VolumeIndex,
    sort: Sort,
    flags: &'a [u16],
    sizes: &'a [u64],
    inodes: &'a [u64],
    ext_ids: &'a [u32],
    name_rank: &'a [u32],
    path_rank: &'a [u32],
    nid_rank: &'a [u32],
    names: StrSection<'a>,
    time: Option<TimeOrder<'a>>,
}

impl<'a> Order<'a> {
    /// `rows` are the rows the order will compare; `also` is one more.
    fn new(
        index: &'a VolumeIndex,
        sort: Sort,
        rows: &[u32],
        also: Option<u32>,
    ) -> Result<Self, IndexError> {
        let bytes = index.bytes();
        let spans = &index.spans;
        let mut order = Self {
            index,
            sort,
            flags: typed(bytes, spans.flags),
            sizes: typed(bytes, spans.size),
            inodes: typed(bytes, spans.inode),
            ext_ids: index.u32s(spans.ext_id),
            name_rank: index.u32s(spans.name_rank),
            path_rank: index.u32s(spans.path_rank),
            nid_rank: index.u32s(spans.nid_rank),
            names: index.strings(spans.names)?,
            time: None,
        };
        if let SortKey::Time(source) = sort.key {
            order.time = Some(order.time_order(source, rows, also));
        }
        Ok(order)
    }

    fn flags_of(&self, row: u32) -> u16 {
        self.flags.get(row as usize).copied().unwrap_or_default()
    }

    fn rank(ranks: &[u32], row: u32) -> u64 {
        u64::from(ranks.get(row as usize).copied().unwrap_or_default())
    }

    /// Picks the cheapest comparison that still orders `rows` as their
    /// timestamp texts order.
    fn time_order(&self, source: TimeSource, rows: &[u32], also: Option<u32>) -> TimeOrder<'a> {
        let index = self.index;
        let column = |field: TimeField| -> (&'a [i64], TimeField) {
            (
                typed(index.bytes(), index.spans.times[field.index()]),
                field,
            )
        };
        let (first, second) = match source {
            TimeSource::Field(field) => (column(field), None),
            TimeSource::CreatedOrBirth => {
                (column(TimeField::Created), Some(column(TimeField::Birth)))
            }
        };
        let mut order = TimeOrder {
            first,
            second,
            mode: TimeMode::Seconds,
        };
        // A value whose text was never parsed has no place among the others
        // short of comparing texts.
        let unparsed = rows.iter().chain(&also).any(|&row| {
            order
                .value(row)
                .is_some_and(|(value, _)| value == TIME_UNPARSED)
        });
        if unparsed {
            order.mode = TimeMode::Text;
            return order;
        }
        // Texts of one column order as its numbers when every text has the
        // same length, or when a shorter text sorts before its extensions:
        // true unless the texts end in `Z`, which sorts after a digit.
        let numeric = |field: TimeField| {
            index.meta.time_rules[field.index()].is_none_or(|rule| {
                matches!(
                    rule,
                    ColumnRule {
                        fraction: Fraction::Fixed(_),
                        ..
                    } | ColumnRule {
                        suffix: Suffix::None | Suffix::PlusZero,
                        ..
                    }
                )
            })
        };
        let one_spelling = match second {
            None => true,
            // Two columns only compare as numbers when they spell alike.
            Some((_, other)) => {
                index.meta.time_rules[first.1.index()] == index.meta.time_rules[other.index()]
            }
        };
        let spelled_by_rule = typed::<u64>(index.bytes(), index.spans.time_keys).is_empty();
        if spelled_by_rule
            && one_spelling
            && numeric(first.1)
            && second.is_none_or(|(_, field)| numeric(field))
        {
            order.mode = TimeMode::Nanos;
        }
        order
    }

    /// The part of the sort key of `row` that is a number. Rows with
    /// different numbers are in the order of those numbers; rows with the
    /// same number are told apart by [`Self::refine`].
    fn key(&self, row: u32) -> u64 {
        let at = row as usize;
        let row_flags = self.flags_of(row);
        let kind = u64::from(row_flags & flag::KIND_MASK);
        match self.sort.key {
            SortKey::KindThenName => (kind << 32) | Self::rank(self.name_rank, row),
            SortKey::Kind => kind,
            SortKey::Name => Self::rank(self.name_rank, row),
            SortKey::NameBytes => 0,
            SortKey::Extension => Self::rank(self.ext_ids, row),
            SortKey::Size => self.sizes.get(at).copied().unwrap_or_default(),
            SortKey::Time(_) => self.time.as_ref().map_or(0, |time| time.key(row)),
            SortKey::LinkTarget => u64::from(
                row_flags & flag::HAS_LINK != 0
                    && self
                        .index
                        .link_target(row)
                        .is_ok_and(|target| !target.is_empty()),
            ),
            SortKey::Inode => {
                if row_flags & flag::HAS_INODE == 0 {
                    0
                } else {
                    self.inodes.get(at).copied().unwrap_or_default()
                }
            }
            SortKey::Path => Self::rank(self.path_rank, row),
            SortKey::Deleted => u64::from(row_flags & flag::DELETED != 0),
        }
    }

    /// Orders two rows whose [`Self::key`] is the same number.
    fn refine(&self, left: u32, right: u32) -> Ordering {
        match self.sort.key {
            SortKey::NameBytes => {
                let name = |row: u32| self.names.bytes_of(row as usize).unwrap_or_default();
                name(left).cmp(name(right))
            }
            SortKey::Time(_) => self
                .time
                .as_ref()
                .map_or(Ordering::Equal, |time| time.refine(self.index, left, right)),
            SortKey::LinkTarget => {
                let target = |row: u32| {
                    if self.flags_of(row) & flag::HAS_LINK == 0 {
                        ""
                    } else {
                        self.index.link_target(row).unwrap_or_default()
                    }
                };
                target(left).cmp(target(right))
            }
            SortKey::Inode => {
                let known = |row: u32| self.flags_of(row) & flag::HAS_INODE != 0;
                known(left).cmp(&known(right))
            }
            SortKey::KindThenName
            | SortKey::Kind
            | SortKey::Name
            | SortKey::Extension
            | SortKey::Size
            | SortKey::Path
            | SortKey::Deleted => Ordering::Equal,
        }
    }

    fn keyed(&self, row: u32) -> Keyed {
        let directory = EntryKind::from_bits(self.flags_of(row)) == EntryKind::Dir;
        Keyed {
            group: u8::from(!(self.sort.directories_first && directory)),
            key: self.key(row),
            row,
        }
    }

    fn compare(&self, left: &Keyed, right: &Keyed) -> Ordering {
        left.group
            .cmp(&right.group)
            .then_with(|| {
                let by_key = left
                    .key
                    .cmp(&right.key)
                    .then_with(|| self.refine(left.row, right.row));
                if self.sort.descending && self.sort.key != SortKey::KindThenName {
                    by_key.reverse()
                } else {
                    by_key
                }
            })
            .then_with(|| {
                Self::rank(self.nid_rank, left.row).cmp(&Self::rank(self.nid_rank, right.row))
            })
            .then(left.row.cmp(&right.row))
    }

    fn keyed_rows(&self, rows: &[u32]) -> Vec<Keyed> {
        rows.par_iter().map(|&row| self.keyed(row)).collect()
    }
}

impl TimeOrder<'_> {
    /// The value the key reads for `row` and the column it comes from.
    fn value(&self, row: u32) -> Option<(i64, TimeField)> {
        let value_of = |(column, field): (&[i64], TimeField)| {
            let value = column.get(row as usize).copied().unwrap_or(TIME_NONE);
            (value != TIME_NONE).then_some((value, field))
        };
        value_of(self.first).or_else(|| self.second.and_then(value_of))
    }

    fn key(&self, row: u32) -> u64 {
        // Shifts the signed range onto the unsigned one, keeping the order.
        // A real value never lands on 0, which is left for rows without a
        // timestamp: the two lowest numbers are the column's markers.
        let unsigned = |value: i64| value as u64 ^ (1 << 63);
        match (self.value(row), &self.mode) {
            (None, _) | (_, TimeMode::Text) => 0,
            (Some((value, _)), TimeMode::Nanos) => unsigned(value),
            (Some((value, _)), TimeMode::Seconds) => unsigned(timestamp::seconds_of_nanos(value)),
        }
    }

    fn refine(&self, index: &VolumeIndex, left: u32, right: u32) -> Ordering {
        // The text of a timestamp, `None` when the row has none or it is
        // empty: both sort first.
        let text = |row: u32| -> Option<Cow<'_, str>> {
            let (_, field) = self.value(row)?;
            index
                .timestamp(row, field)
                .ok()
                .flatten()
                .filter(|text| !text.is_empty())
        };
        match self.mode {
            TimeMode::Nanos => Ordering::Equal,
            TimeMode::Seconds | TimeMode::Text => text(left).cmp(&text(right)),
        }
    }
}

impl VolumeIndex {
    /// `rows` in the order `sort` gives them.
    pub fn sorted(&self, rows: &[u32], sort: Sort) -> Result<Vec<u32>, IndexError> {
        let order = Order::new(self, sort, rows, None)?;
        let mut keyed = order.keyed_rows(rows);
        keyed.par_sort_unstable_by(|left, right| order.compare(left, right));
        Ok(keyed.into_iter().map(|keyed| keyed.row).collect())
    }

    /// The rows at positions `skip..skip + limit` of the order `sort` gives
    /// `rows`, without ordering the rest.
    pub fn page(
        &self,
        rows: &[u32],
        sort: Sort,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<u32>, IndexError> {
        let order = Order::new(self, sort, rows, None)?;
        let mut keyed = order.keyed_rows(rows);
        let compare = |left: &Keyed, right: &Keyed| order.compare(left, right);
        let start = skip.min(keyed.len());
        if start > 0 && start < keyed.len() {
            keyed.select_nth_unstable_by(start, compare);
        }
        let rest = keyed.get_mut(start..).unwrap_or_default();
        let take = limit.min(rest.len());
        if take > 0 && take < rest.len() {
            rest.select_nth_unstable_by(take, compare);
        }
        let page = rest.get_mut(..take).unwrap_or_default();
        page.sort_unstable_by(compare);
        Ok(page.iter().map(|keyed| keyed.row).collect())
    }

    /// How many rows of `sorted`, which is in the order of `sort`, do not
    /// come after `row`: where a page that continues after `row` starts.
    pub fn position_after(
        &self,
        sorted: &[u32],
        sort: Sort,
        row: u32,
    ) -> Result<usize, IndexError> {
        self.index_of(row)?;
        let order = Order::new(self, sort, sorted, Some(row))?;
        let target = order.keyed(row);
        Ok(sorted.partition_point(|&other| order.compare(&order.keyed(other), &target).is_le()))
    }
}
