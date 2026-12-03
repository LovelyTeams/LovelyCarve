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

use crate::columns::{SparseIds, SplitIds};
use crate::file::Kind;

/// Extension of a timeline segment file, without the dot.
pub const FILE_EXTENSION: &str = "lct";
/// Version of the format this crate reads and writes.
pub const FORMAT_VERSION: u32 = 1;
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

/// Section ids of format version 1.
pub(crate) mod section {
    use super::{SparseIds, SplitIds};

    /// The caller's description of the segment, opaque bytes.
    pub const META: u32 = 1;
    /// i64 per row, ascending.
    pub const TIME: u32 = 2;
    /// Class id per row.
    pub const CLASS: u32 = 3;
    pub const CLASS_APP_OFFSETS: u32 = 4;
    pub const CLASS_APP_BYTES: u32 = 5;
    /// i64 per class.
    pub const CLASS_TYPE: u32 = 6;
    pub const CLASS_FLAG_OFFSETS: u32 = 7;
    pub const CLASS_FLAG_BYTES: u32 = 8;
    pub const CLASS_TASK_OFFSETS: u32 = 9;
    pub const CLASS_TASK_BYTES: u32 = 10;
    /// Rows per class.
    pub const CLASS_ROWS: u32 = 11;
    /// The deleted rows, ascending.
    pub const DELETED: u32 = 12;
    pub const OID: SplitIds = SplitIds {
        prefix: 13,
        prefix_offsets: 14,
        prefix_bytes: 15,
        suffix_offsets: 16,
        suffix_bytes: 17,
    };
    pub const CONTENT: SplitIds = SplitIds {
        prefix: 18,
        prefix_offsets: 19,
        prefix_bytes: 20,
        suffix_offsets: 21,
        suffix_bytes: 22,
    };
    pub const EXTRA: SparseIds = SparseIds {
        rows: 23,
        offsets: 24,
        bytes: 25,
    };
}

#[cfg(test)]
mod tests;
