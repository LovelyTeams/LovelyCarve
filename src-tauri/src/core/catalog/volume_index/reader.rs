//! One opened volume index, and every question the rest of the application
//! asks it.
//!
//! An index file is either a columnar index (`.lcx`) or a SQLite index of
//! the earlier format. [`open`] tells them apart by the file name, and each
//! function here answers from whichever it was given, so no caller opens a
//! connection or writes SQL. The answers of the two agree, with the
//! differences listed in the module documentation of
//! [`crate::core::catalog::volume_index`].

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use rusqlite::Connection;
use volume_index::{VolumeIndex, FILE_EXTENSION};

use super::types::{
    ChildCounts, FileFilter, FileHit, FileScope, FlatExtCounts, FlatIndexPage, FlatPageQuery,
    IndexMeta, IndexedFile, IndexedRow, NodePage, NodeRow,
};
use super::{directory, flat, lookup, scan};
use crate::core::catalog::directory_query::{self, DirectoryQuery};
use crate::core::catalog::filedb::{
    filedb_file, filedb_flat, filedb_query, filedb_scan, filedb_subtree,
};
use crate::core::filesystem::tree::fs_tree::FsNode;

/// A SQLite index file, opened read-only.
pub struct SqliteIndex {
    pub(crate) path: PathBuf,
    pub(crate) connection: Connection,
}

/// An opened volume index.
pub enum IndexReader {
    Sqlite(Box<SqliteIndex>),
    Columnar(Arc<VolumeIndex>),
}

impl IndexReader {
    /// A columnar index that is already open, such as one kept in memory.
    pub fn columnar(index: Arc<VolumeIndex>) -> Self {
        Self::Columnar(index)
    }
}

/// Opens the index file at `path` for reading. Nothing is kept between
/// calls: the file is released when the reader is dropped.
pub fn open(path: &Path) -> anyhow::Result<IndexReader> {
    if path
        .extension()
        .is_some_and(|extension| extension == FILE_EXTENSION)
    {
        return Ok(IndexReader::Columnar(Arc::new(super::open_columnar(path)?)));
    }
    Ok(IndexReader::Sqlite(Box::new(SqliteIndex {
        connection: filedb_file::open_reader(path)?,
        path: path.to_path_buf(),
    })))
}

/// What the index says about itself: the volume it covers, the walk it came
/// from and how many rows it holds.
pub fn meta(reader: &IndexReader) -> anyhow::Result<IndexMeta> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_file::read_meta(&sqlite.connection),
        IndexReader::Columnar(index) => {
            let identity = index.identity();
            let summary = index.summary();
            Ok(IndexMeta {
                image_id: identity.image_id.clone(),
                volume_key: identity.volume_key.clone(),
                vol_id: identity.vol_id,
                built_at: identity.built_at.clone(),
                fingerprint: identity.fingerprint.clone(),
                entry_count: summary.entry_count,
                truncated: summary.truncated,
                indexed_at: identity.indexed_at.clone(),
            })
        }
    }
}

/// Runs the full check on the index: every section's checksum, the tree
/// shape, the strings and the row orders. Opening an index checks its header
/// and section table only. An index of the earlier SQLite format carries
/// nothing to check it against, so it does not pass.
pub fn verify(reader: &IndexReader) -> anyhow::Result<()> {
    match reader {
        IndexReader::Sqlite(sqlite) => anyhow::bail!(
            "index {} is of the earlier format and cannot be verified",
            sqlite.path.display()
        ),
        IndexReader::Columnar(index) => index.verify().context("verify volume index"),
    }
}

/// Every child of `parent_id` in natural name order; `None` when the walk
/// did not cover it.
pub fn children(reader: &IndexReader, parent_id: &str) -> anyhow::Result<Option<Vec<FsNode>>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_query::children(&sqlite.path, parent_id),
        IndexReader::Columnar(index) => lookup::children(index, parent_id),
    }
}

/// One page of the children of `parent_id` in natural name order, continued
/// from `cursor`.
pub fn children_page(
    reader: &IndexReader,
    parent_id: &str,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> anyhow::Result<Option<NodePage>> {
    match reader {
        IndexReader::Sqlite(sqlite) => {
            filedb_query::children_page(&sqlite.path, parent_id, cursor, page_size)
        }
        IndexReader::Columnar(index) => lookup::children_page(index, parent_id, cursor, page_size),
    }
}

/// Child counts of the covered ids among `parent_ids`, keyed as `parent_key`
/// spells them.
pub fn child_counts(
    reader: &IndexReader,
    parent_ids: &[String],
) -> anyhow::Result<HashMap<String, ChildCounts>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_query::child_counts(&sqlite.path, parent_ids),
        IndexReader::Columnar(index) => lookup::child_counts(index, parent_ids),
    }
}

/// How many rows of each kind are listed under `parent_id`, by kind name.
pub fn category_summary(
    reader: &IndexReader,
    parent_id: &str,
) -> anyhow::Result<Option<Vec<(String, u64)>>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_query::category_summary(&sqlite.path, parent_id),
        IndexReader::Columnar(index) => lookup::category_summary(index, parent_id),
    }
}

/// The row of one node id.
pub fn node_row(reader: &IndexReader, nid: &str) -> anyhow::Result<Option<NodeRow>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_query::node_row(&sqlite.connection, nid),
        IndexReader::Columnar(index) => lookup::node_row(index, nid),
    }
}

/// A row by its full path, compared without case.
pub fn node_row_by_path(reader: &IndexReader, full_path: &str) -> anyhow::Result<Option<NodeRow>> {
    match reader {
        IndexReader::Sqlite(sqlite) => {
            filedb_query::node_row_by_path(&sqlite.connection, full_path)
        }
        IndexReader::Columnar(index) => lookup::node_row_by_path(index, full_path),
    }
}

/// The node carrying `nid` and the id it is listed under.
pub fn node_with_parent(
    reader: &IndexReader,
    nid: &str,
) -> anyhow::Result<Option<(FsNode, String)>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_scan::node_with_parent(&sqlite.connection, nid),
        IndexReader::Columnar(index) => scan::node_with_parent(index, nid),
    }
}

/// The node id of a metadata address. Path-addressed rows (both words zero)
/// are told apart by their full path, compared without case.
pub fn node_id_for_meta_addr(
    reader: &IndexReader,
    meta_addr: i64,
    meta_addr_high: i64,
    full_path: Option<&str>,
) -> anyhow::Result<Option<String>> {
    match reader {
        IndexReader::Sqlite(sqlite) => {
            filedb_query::node_id_for_meta_addr(&sqlite.path, meta_addr, meta_addr_high, full_path)
        }
        IndexReader::Columnar(index) => {
            lookup::node_id_for_meta_addr(index, meta_addr, meta_addr_high, full_path)
        }
    }
}

/// Whether a live, non-directory row sits anywhere below `parent_id`; `None`
/// when the index cannot tell.
pub fn subtree_has_file(reader: &IndexReader, parent_id: &str) -> anyhow::Result<Option<bool>> {
    match reader {
        IndexReader::Sqlite(sqlite) => {
            filedb_subtree::subtree_has_file_in(&sqlite.connection, parent_id)
        }
        IndexReader::Columnar(index) => lookup::subtree_has_file(index, parent_id),
    }
}

/// [`subtree_has_file`] for many directories; one the index cannot judge is
/// left out of the map.
pub fn subtree_has_files(
    reader: &IndexReader,
    parent_ids: &[String],
) -> anyhow::Result<HashMap<String, bool>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_subtree::subtree_has_files(&sqlite.path, parent_ids),
        IndexReader::Columnar(index) => lookup::subtree_has_files(index, parent_ids),
    }
}

/// One page of the flat listing `query` asks for, or the window the caller
/// merges with other sources.
pub fn flat_page(
    reader: &IndexReader,
    query: &FlatPageQuery<'_>,
) -> anyhow::Result<Option<FlatIndexPage>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_flat::flat_page(&sqlite.path, query),
        IndexReader::Columnar(index) => flat::flat_page(index, query),
    }
}

/// How many files each extension has below `parent_id`.
pub fn flat_ext_counts(
    reader: &IndexReader,
    volume_key: &str,
    parent_id: &str,
) -> anyhow::Result<Option<FlatExtCounts>> {
    match reader {
        IndexReader::Sqlite(sqlite) => {
            filedb_flat::flat_ext_counts(&sqlite.path, volume_key, parent_id)
        }
        IndexReader::Columnar(index) => flat::flat_ext_counts(index, volume_key, parent_id),
    }
}

/// The generic filter path over the whole volume, in natural name order,
/// paged by offset.
pub fn query_files(reader: &IndexReader, filter: &FileFilter) -> anyhow::Result<Vec<FileHit>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_query::query_files(&sqlite.path, filter),
        IndexReader::Columnar(index) => flat::query_files(index, filter),
    }
}

/// One page of the directory `parent` under `query`, continued from
/// `cursor`; `None` when the walk did not cover the directory.
pub fn indexed_page(
    reader: &IndexReader,
    parent: &str,
    query: &DirectoryQuery,
    cursor: Option<&str>,
    limit: usize,
) -> anyhow::Result<Option<NodePage>> {
    match reader {
        IndexReader::Sqlite(sqlite) => {
            directory_query::indexed_page(&sqlite.path, parent, query, cursor, limit)
        }
        IndexReader::Columnar(index) => {
            directory::indexed_page(index, parent, query, cursor, limit)
        }
    }
}

/// How many rows the index holds.
pub fn row_count(reader: &IndexReader) -> anyhow::Result<u64> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_scan::row_count(&sqlite.connection),
        IndexReader::Columnar(index) => Ok(scan::row_count(index)),
    }
}

/// Hands every row to `visit` until it breaks. `Break` when it did.
pub fn visit_rows(
    reader: &IndexReader,
    visit: &mut dyn FnMut(IndexedRow<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_scan::visit_rows(&sqlite.connection, visit),
        IndexReader::Columnar(index) => scan::visit_rows(index, visit),
    }
}

/// Hands the files of the index to `visit` until it breaks: all of them, or
/// with a `scope` the ones it names. Directories, links and the rows that
/// stand for unallocated space are left out.
pub fn visit_files(
    reader: &IndexReader,
    scope: Option<&FileScope>,
    visit: &mut dyn FnMut(IndexedFile<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    match reader {
        IndexReader::Sqlite(sqlite) => filedb_scan::visit_files(&sqlite.connection, scope, visit),
        IndexReader::Columnar(index) => scan::visit_files(index, scope, visit),
    }
}
