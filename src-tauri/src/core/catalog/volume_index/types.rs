//! What the catalog's index queries take and return.

use std::collections::HashSet;

pub use crate::core::catalog::filedb::filedb_file::IndexMeta;
pub use crate::core::catalog::filedb::filedb_flat::{FlatExtCounts, FlatIndexPage, FlatPageQuery};
pub(crate) use crate::core::catalog::filedb::filedb_query::parent_key;
pub use crate::core::catalog::filedb::filedb_query::{
    ChildCounts, FileFilter, FileHit, NodePage, NodeRow,
};
pub use crate::core::catalog::filedb::filedb_store::IndexSource;

/// One row of an index, as the timeline projection reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexedRow<'a> {
    pub nid: &'a str,
    /// The row's path within the volume.
    pub path: &'a str,
    /// The modification time as the walk spelled it.
    pub modified: Option<&'a str>,
    pub deleted: bool,
}

/// One file of an index, as a content search reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexedFile<'a> {
    pub nid: &'a str,
    pub name: &'a str,
    pub size: u64,
    /// The file's path within the volume.
    pub path: &'a str,
    pub deleted: bool,
}

/// The files of one index a search is limited to: everything below the named
/// directories, and the named files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileScope {
    /// Node ids of directories.
    pub directories: Vec<String>,
    /// Node ids of files.
    pub files: HashSet<String>,
}
