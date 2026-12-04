//! What the catalog's index queries take and return.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::core::catalog::flat_query::{FlatFileFilter, FlatSort};
use crate::core::filesystem::tree::fs_tree::{FsNode, FsWalkEntry};
use crate::core::filesystem::tree::unreadable::UnreadableDirectory;

/// The largest page a listing or a file query returns.
pub(crate) const MAX_PAGE_SIZE: usize = 5_000;

/// The volume an index is built for and the walk its rows come from.
#[derive(Debug, Clone)]
pub struct IndexSource<'a> {
    pub image_id: &'a str,
    pub volume_key: &'a str,
    /// Position in the image's filesystem array (`fs_all`).
    pub vol_id: i64,
    /// When the walk started, RFC 3339. A publication is the newer one when
    /// its walk started later.
    pub built_at: &'a str,
    pub fingerprint: &'a str,
    /// The walk stopped at its entry cap.
    pub truncated: bool,
}

/// What an index says about itself: the volume it covers, the walk it came
/// from and how many rows it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexMeta {
    pub image_id: String,
    pub volume_key: String,
    pub vol_id: i64,
    /// When the walk behind the index started.
    pub built_at: String,
    pub fingerprint: String,
    pub entry_count: u64,
    pub truncated: bool,
    pub indexed_at: String,
}

/// One page of a listing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodePage {
    pub items: Vec<FsNode>,
    pub next_cursor: Option<String>,
    pub total: Option<usize>,
    pub truncated: bool,
}

/// How many rows a directory lists. `inexact` marks the counts of a walk
/// that was cut short.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildCounts {
    pub count: u64,
    pub deleted: u64,
    pub inexact: bool,
}

/// The filter of the generic file query. [`FileFilter::normalized`]
/// lowercases the text needles, which are compared with the lowercase names
/// and paths of the index.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct FileFilter {
    pub name_prefix: Option<String>,
    pub name_contains: Option<String>,
    /// Case-insensitive glob over the whole name: `*`, `?`, `[abc]`, `[^abc]`.
    pub name_glob: Option<String>,
    pub path_prefix: Option<String>,
    pub path_contains: Option<String>,
    pub extensions: Vec<String>,
    pub kinds: Vec<String>,
    pub min_size: Option<i64>,
    pub max_size: Option<i64>,
    pub is_delete: Option<i64>,
    pub limit: usize,
    pub offset: usize,
}

impl FileFilter {
    pub fn normalized(mut self) -> Self {
        self.name_prefix = self.name_prefix.take().map(|v| v.to_lowercase());
        self.name_contains = self.name_contains.take().map(|v| v.to_lowercase());
        self.name_glob = self.name_glob.take().map(|v| v.to_lowercase());
        self.path_prefix = self.path_prefix.take().map(|v| v.to_lowercase());
        self.path_contains = self.path_contains.take().map(|v| v.to_lowercase());
        self.extensions = self
            .extensions
            .iter()
            .map(|v| v.trim_start_matches('.').to_lowercase())
            .collect();
        self
    }
}

/// One row of the generic file query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileHit {
    pub nid: String,
    pub name: String,
    pub full_path: String,
    pub kind: String,
    pub size: i64,
    pub is_delete: i64,
}

/// One indexed node's place in the tree (locating a node, resolving a scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    pub nid: String,
    /// The id the node is listed under.
    pub pid: String,
    pub name: String,
    pub kind: String,
    pub full_path: String,
}

/// One flat listing query against an index.
pub struct FlatPageQuery<'a> {
    pub volume_key: &'a str,
    pub parent_id: &'a str,
    pub filter: &'a FlatFileFilter,
    pub sort: FlatSort,
    pub skip: usize,
    pub limit: usize,
    /// Set when the caller merges this volume with other sources (a start
    /// that spans volumes): the answer is a window, not the final page.
    pub force_window: bool,
    /// Where a window starts. Merged with spliced rows, the index rows that
    /// can land in `[skip, skip + limit)` lie in
    /// `[skip - spliced rows, skip + limit)`, since a row's place in the
    /// merged order is never below its own. The caller narrows the window
    /// with the number of spliced rows it has cached, so that a deep page
    /// does not read from row 0; without a cache it passes 0.
    pub window_floor: usize,
}

/// What an index answers to a flat listing query. With `windowed`, `items`
/// are the first rows of the order up to `skip + limit` and
/// `FlatPageAssembler` cuts the page; otherwise they are the page.
#[derive(Debug, Clone)]
pub struct FlatIndexPage {
    pub items: Vec<FsWalkEntry>,
    pub total: u64,
    /// The deleted directories in range, as `(node id, path relative to the
    /// start)`; the command layer splices their subtrees in live.
    pub deleted_dirs: Vec<(String, String)>,
    /// The live directories in range the walk could not read: their files are
    /// missing from the listing.
    pub unreadable: Vec<UnreadableDirectory>,
    pub windowed: bool,
}

/// How many files each extension has below a start (files only, as the
/// category bar counts). `deleted_dirs` is as in
/// [`FlatIndexPage::deleted_dirs`]: what is below them is counted after the
/// command layer has spliced it in.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlatExtCounts {
    /// Lowercase extension to count; the key of files without one is empty.
    pub counts: BTreeMap<String, u64>,
    pub total: u64,
    pub deleted_dirs: Vec<(String, String)>,
}

/// The key a parent id is looked up by: an empty id is the root.
pub(crate) fn parent_key(parent_id: &str) -> &str {
    if parent_id.trim().is_empty() {
        "root"
    } else {
        parent_id
    }
}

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

/// One row of an index in full: the node the walk produced, where it was
/// listed and its path.
#[derive(Clone, Debug)]
pub struct IndexedNode<'a> {
    /// The row's number in the index.
    pub row: u32,
    /// The id the node is listed under.
    pub parent: &'a str,
    /// The node's path within the volume.
    pub path: &'a str,
    pub node: FsNode,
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
