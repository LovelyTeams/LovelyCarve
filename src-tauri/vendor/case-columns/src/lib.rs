//! Immutable columnar files for the event lists of a case: timeline
//! segments ([`timeline`]) and global search hit chunks ([`hits`]).
//!
//! Both are derived data that is written once and then only read: a builder
//! collects the rows, lays them out as columns and writes one file to a new
//! name; a reader maps the file and answers from its columns. Nothing is
//! updated in place; a rebuild produces a new file. The container is shared
//! (`file`): a header, checksummed sections and a section table, opened
//! without reading section data and fully checked by `verify`.
//!
//! The crate knows nothing about the application; it stores the fields it is
//! handed and answers the queries the timeline and the search result table
//! make.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

#[cfg(not(target_endian = "little"))]
compile_error!("column files are little-endian and are read in place");

mod civil;
mod columns;
mod error;
mod file;
pub mod hits;
mod packed;
mod split;
mod text;
pub mod timeline;

pub use civil::{bucket_key, BucketUnit};
pub use error::ColumnError;
pub use hits::HitView;
pub use text::{MatchState, TextMatcher};
