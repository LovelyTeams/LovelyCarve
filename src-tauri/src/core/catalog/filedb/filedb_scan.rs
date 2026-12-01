//! Whole-table reads of a SQLite volume index: every row for the timeline,
//! the files a content search reads, and single nodes with the id they are
//! listed under.

use std::ops::ControlFlow;

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};

use crate::core::catalog::filedb::filedb_query::{deserialize_node, node_row};
use crate::core::catalog::volume_index::{FileScope, IndexedFile, IndexedRow};
use crate::core::filesystem::meta_addr::IS_DELETE_DELETED;
use crate::core::filesystem::tree::fs_tree::FsNode;

/// How many rows the index holds.
pub fn row_count(conn: &Connection) -> anyhow::Result<u64> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM filedb", [], |row| row.get(0))?;
    u64::try_from(count).context("filedb row count is negative")
}

/// Hands every row to `visit`, in walk order, until it breaks.
pub fn visit_rows(
    conn: &Connection,
    visit: &mut dyn FnMut(IndexedRow<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    let mut statement =
        conn.prepare("SELECT nid, full_path, mtime, is_delete FROM filedb ORDER BY ordinal")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let flow = visit(IndexedRow {
            nid: row.get_ref(0)?.as_str()?,
            path: row.get_ref(1)?.as_str()?,
            modified: row.get_ref(2)?.as_str_or_null()?,
            deleted: row.get::<_, i64>(3)? == IS_DELETE_DELETED,
        })?;
        if flow.is_break() {
            return Ok(flow);
        }
    }
    Ok(ControlFlow::Continue(()))
}

/// Hands the files of the index to `visit`, in table order, until it
/// breaks: all of them, or with a `scope` the ones it names. A directory of
/// the scope covers every row whose lowercase path lies under its own.
pub fn visit_files(
    conn: &Connection,
    scope: Option<&FileScope>,
    visit: &mut dyn FnMut(IndexedFile<'_>) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<ControlFlow<()>> {
    let mut subtrees: Vec<(String, String)> = Vec::new();
    if let Some(scope) = scope {
        for nid in &scope.directories {
            if let Some(directory) = node_row(conn, nid)? {
                let low = directory.full_path.to_lowercase();
                let high = format!("{low}/\u{10FFFF}");
                subtrees.push((low, high));
            }
        }
    }
    let mut statement = conn.prepare(
        "SELECT nid, name, size, full_path, full_path_low, is_delete FROM filedb
         WHERE kind = 'file' AND nid NOT LIKE 'unalloc:%' AND nid NOT LIKE 'diskgap:%'",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let nid = row.get_ref(0)?.as_str()?;
        if let Some(scope) = scope {
            let path_low = row.get_ref(4)?.as_str()?;
            let below = subtrees
                .iter()
                .any(|(low, high)| path_low >= low.as_str() && path_low < high.as_str());
            if !below && !scope.files.contains(nid) {
                continue;
            }
        }
        let flow = visit(IndexedFile {
            nid,
            name: row.get_ref(1)?.as_str()?,
            size: row.get::<_, i64>(2)?.max(0) as u64,
            path: row.get_ref(3)?.as_str()?,
            deleted: row.get::<_, i64>(5)? == IS_DELETE_DELETED,
        })?;
        if flow.is_break() {
            return Ok(flow);
        }
    }
    Ok(ControlFlow::Continue(()))
}

/// The node carrying `nid` and the id it is listed under.
pub fn node_with_parent(conn: &Connection, nid: &str) -> anyhow::Result<Option<(FsNode, String)>> {
    conn.query_row(
        "SELECT node_json, pid FROM filedb WHERE nid = ?1",
        params![nid],
        |row| Ok((deserialize_node(row, 0)?, row.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(Into::into)
}
