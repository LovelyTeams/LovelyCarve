//! Immutable columnar index of one volume's file tree.
//!
//! A walk of a volume hands its rows to an [`IndexBuilder`], which sorts them,
//! lays them out in pre-order and writes one file. A [`VolumeIndex`] maps that
//! file read-only and answers every question from its columns:
//!
//! * a directory's subtree is the contiguous row range after it;
//! * its children are reached by hopping over each child's subtree, and come
//!   out in natural name order;
//! * a path is the chain of names up to the volume root, so paths are not
//!   stored.
//!
//! The file is written once and never modified. Rebuilding produces a new
//! file.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

#[cfg(not(target_endian = "little"))]
compile_error!("the volume index is little-endian and is read in place");

mod builder;
mod entry;
mod error;
mod format;
mod meta;
mod natural;
mod reader;
mod strings;
#[cfg(test)]
mod tests;
mod timestamp;

pub use builder::{extension_of, BuildStats, BuiltIndex, IndexBuilder};
pub use entry::{
    DirStats, Entry, EntryFields, EntryKind, IndexIdentity, IndexSummary, TimeField, Unreadable,
};
pub use error::IndexError;
pub use format::{FILE_EXTENSION, FORMAT_VERSION, MAX_ROWS};
pub use natural::natural_cmp;
pub use reader::{
    Children, ExtensionRule, Filter, KindRule, KindSet, NameRule, Parent, PathRule, Scope,
    SectionInfo, Sort, SortKey, TimeSource, TimeWindow, VolumeIndex,
};
