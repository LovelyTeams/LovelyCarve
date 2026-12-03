//! Timeline segments: events sorted by time, one file per source group (the
//! file and journal events of an evidence, or the timeline points of one
//! plugin run).
//!
//! An event is a time (Unix seconds), a class — source application, data
//! type number, time role and source task, stored once per distinct
//! combination — whether its source is deleted, and three strings: the
//! source record key (`oid`), the description (`content`) and a detail
//! (`extra`). Rows are sorted by time, ties in arrival order, so a time
//! range is a binary search and an ordered page is an offset.
//!
//! Strings that repeat a prefix are split at their last separator: a path's
//! directory (`/`) and an id's volume part (`:`) are dictionary entries, and
//! each row keeps only the rest. `extra` is empty for most events and stored
//! only for the rows that have one; deleted rows are listed by row number.
//! These texts are kept in compressed blocks: a page decodes a few of them,
//! and a text filter walks all of them on several threads.
//!
//! [`Selection`] answers every timeline query over a list of segments: what
//! a filter keeps, how many, an ordered page, bucket counts, and a walk over
//! everything for an export. Its order is (time, segment, row), so several
//! segments read as one timeline.

mod builder;
mod query;
mod reader;

pub use builder::{BuiltSegment, SegmentBuilder};
pub use query::{group_counts, time_range, Filter, GroupRule, Selection};
pub use reader::{Class, Event, Segment, SegmentView};

use crate::file::Kind;

/// Extension of a timeline segment file, without the dot.
pub const FILE_EXTENSION: &str = "lct";
/// Version of the format this crate reads and writes.
pub const FORMAT_VERSION: u32 = 2;
/// Most rows one segment holds: row numbers are 32-bit.
pub const MAX_ROWS: usize = u32::MAX as usize - 1;

pub(crate) const KIND: Kind = Kind {
    magic: *b"LCTMLINE",
    version: FORMAT_VERSION,
    name: "timeline segment",
};

/// The fields of one event handed to [`SegmentBuilder::push`].
#[derive(Clone, Copy, Debug)]
pub struct EventFields<'a> {
    /// Unix seconds.
    pub time: i64,
    pub from_app: &'a str,
    pub data_type: i32,
    pub tl_flag: &'a str,
    pub tid: &'a str,
    pub deleted: bool,
    pub oid: &'a str,
    pub content: &'a str,
    pub extra: &'a str,
}

/// Section ids of format version 2.
pub(crate) mod section {
    use crate::packed::PackedIds;
    use crate::split::{PackedSparseIds, SplitIds};

    /// The caller's description of the segment, opaque bytes.
    pub const META: u32 = 1;
    /// The first time, and the distance of every row's time from it
    /// (ascending).
    pub const TIME: (u32, u32) = (2, 3);
    /// Class id per row.
    pub const CLASS: u32 = 4;
    pub const CLASS_APP_OFFSETS: u32 = 5;
    pub const CLASS_APP_BYTES: u32 = 6;
    /// i64 per class.
    pub const CLASS_TYPE: u32 = 7;
    pub const CLASS_FLAG_OFFSETS: u32 = 8;
    pub const CLASS_FLAG_BYTES: u32 = 9;
    pub const CLASS_TASK_OFFSETS: u32 = 10;
    pub const CLASS_TASK_BYTES: u32 = 11;
    /// Rows per class.
    pub const CLASS_ROWS: u32 = 12;
    /// The deleted rows, ascending.
    pub const DELETED: u32 = 13;
    pub const OID: SplitIds = SplitIds {
        prefix: 14,
        prefixes: PackedIds::from(15),
        suffixes: PackedIds::from(19),
    };
    pub const CONTENT: SplitIds = SplitIds {
        prefix: 23,
        prefixes: PackedIds::from(24),
        suffixes: PackedIds::from(28),
    };
    pub const EXTRA: PackedSparseIds = PackedSparseIds {
        rows: 32,
        values: PackedIds::from(33),
    };
}

#[cfg(test)]
mod tests;
