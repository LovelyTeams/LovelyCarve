//! Listings, counts and node lookups on a volume index.
//!
//! A parent id is covered when the walk listed it: the volume itself, or a
//! live directory. For anything else (an unknown id, a file, a deleted
//! directory, which the walk never expands, a directory it could not read or
//! did not reach before its entry cap) the listing functions answer `None`,
//! and the caller lists it live.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use anyhow::Context;
use volume_index::{DirStats, EntryKind, VolumeIndex};

use super::filters::node_kind;
use super::node_at;
use super::types::{parent_key, ChildCounts, NodePage, NodeRow, MAX_PAGE_SIZE};
use crate::core::catalog::flat_query::kind_name;
use crate::core::common::error::Failure;
use crate::core::common::natsort::natural_cmp;
use crate::core::filesystem::tree::fs_tree::FsNode;

const DEFAULT_PAGE_SIZE: usize = 500;

/// The cursor after `node` in a listing: its name and id, in hex.
fn cursor_for_node(node: &FsNode) -> String {
    format!(
        "{}:{}",
        hex::encode(node.name.as_bytes()),
        hex::encode(node.id.as_bytes())
    )
}

/// The name and id a listing cursor stands after.
fn decode_cursor(cursor: &str) -> anyhow::Result<(String, String)> {
    let (name_hex, id_hex) = cursor
        .split_once(':')
        .context(Failure::invalid_input("invalid node page cursor"))?;
    let name = String::from_utf8(hex::decode(name_hex).context("decode cursor name")?)
        .context("cursor name is not utf8")?;
    let id = String::from_utf8(hex::decode(id_hex).context("decode cursor id")?)
        .context("cursor id is not utf8")?;
    Ok((name, id))
}

/// What a covered parent id lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Listing {
    /// The top level of the volume.
    Root,
    /// The rows under this directory row.
    Directory(u32),
}

impl Listing {
    /// The parent row of the listed rows; `None` for the top level.
    pub(crate) fn parent(self) -> Option<u32> {
        match self {
            Self::Root => None,
            Self::Directory(row) => Some(row),
        }
    }
}

/// The directory row whose children are the rows listed under node id `nid`:
/// the first directory row carrying it.
pub(crate) fn directory_row(index: &VolumeIndex, nid: &str) -> anyhow::Result<Option<u32>> {
    for &row in index.rows_by_nid(nid)? {
        if index.kind(row)? == EntryKind::Dir {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

/// The listing of `parent_id`, `None` when the walk did not cover it.
pub(crate) fn walked_listing(
    index: &VolumeIndex,
    parent_id: &str,
) -> anyhow::Result<Option<Listing>> {
    let key = parent_key(parent_id);
    if key == index.identity().volume_key {
        return Ok(index.summary().root_walked.then_some(Listing::Root));
    }
    // The id is covered when one of its rows is a live directory; its rows
    // hang under the first directory row carrying it.
    let mut walked = false;
    let mut directory = None;
    for &row in index.rows_by_nid(key)? {
        walked |= index.is_walked(row)?;
        if directory.is_none() && index.kind(row)? == EntryKind::Dir {
            directory = Some(row);
        }
    }
    Ok(directory.filter(|_| walked).map(Listing::Directory))
}

/// Child counts of a listing.
fn stats_of(index: &VolumeIndex, listing: Listing) -> anyhow::Result<DirStats> {
    match listing {
        Listing::Root => Ok(index.summary().root),
        Listing::Directory(row) => index
            .dir_stats(row)
            .with_context(|| format!("index row {row} has no directory statistics")),
    }
}

/// One page of the children of `parent_id` in natural name order, continued
/// from `cursor`.
pub fn children_page(
    index: &VolumeIndex,
    parent_id: &str,
    cursor: Option<&str>,
    page_size: Option<usize>,
) -> anyhow::Result<Option<NodePage>> {
    let Some(listing) = walked_listing(index, parent_id)? else {
        return Ok(None);
    };
    let page_size = page_size
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);
    let total = stats_of(index, listing)?.children as usize;
    let mut after = cursor.map(decode_cursor).transpose()?;
    let mut items = Vec::new();
    for row in index.children(listing.parent()) {
        // The children are in (natural name, node id) order, the order of
        // the cursor: once one is past it, all the following are.
        if let Some((name, id)) = &after {
            let order = natural_cmp(index.name(row)?, name);
            let order = match order {
                Ordering::Equal => index.nid(row)?.cmp(id.as_str()),
                decided => decided,
            };
            if order != Ordering::Greater {
                continue;
            }
            after = None;
        }
        items.push(node_at(index, row)?);
        if items.len() > page_size {
            break;
        }
    }
    let has_more = items.len() > page_size;
    items.truncate(page_size);
    let next_cursor = if has_more {
        items.last().map(cursor_for_node)
    } else {
        None
    };
    Ok(Some(NodePage {
        items,
        next_cursor,
        total: Some(total),
        truncated: false,
    }))
}

/// Every child of `parent_id` in natural name order.
pub fn children(index: &VolumeIndex, parent_id: &str) -> anyhow::Result<Option<Vec<FsNode>>> {
    let Some(listing) = walked_listing(index, parent_id)? else {
        return Ok(None);
    };
    index
        .children(listing.parent())
        .map(|row| node_at(index, row))
        .collect::<anyhow::Result<Vec<_>>>()
        .map(Some)
}

/// Child counts of the covered ids among `parent_ids`, keyed as
/// [`parent_key`] spells them. A truncated index marks every count inexact.
pub fn child_counts(
    index: &VolumeIndex,
    parent_ids: &[String],
) -> anyhow::Result<HashMap<String, ChildCounts>> {
    let inexact = index.summary().truncated;
    let mut counts = HashMap::with_capacity(parent_ids.len());
    for parent_id in parent_ids {
        let key = parent_key(parent_id);
        if counts.contains_key(key) {
            continue;
        }
        if let Some(listing) = walked_listing(index, key)? {
            let stats = stats_of(index, listing)?;
            counts.insert(
                key.to_string(),
                ChildCounts {
                    count: u64::from(stats.children),
                    deleted: u64::from(stats.deleted_children),
                    inexact,
                },
            );
        }
    }
    Ok(counts)
}

/// The rows listed under `parent_id`, covered or not: the top level, the
/// children of a directory (live or deleted), or the rows of a parent the
/// index holds no row for.
fn rows_listed_under(index: &VolumeIndex, parent_id: &str) -> anyhow::Result<Vec<u32>> {
    let key = parent_key(parent_id);
    if key == index.identity().volume_key {
        return Ok(index.children(None).collect());
    }
    if let Some(row) = directory_row(index, key)? {
        return Ok(index.children(Some(row)).collect());
    }
    for (id, rows) in index.orphan_groups()? {
        if id == key {
            return Ok(index.orphan_children(rows).collect());
        }
    }
    Ok(Vec::new())
}

/// How many rows of each kind are listed under `parent_id`, by kind name.
pub fn category_summary(
    index: &VolumeIndex,
    parent_id: &str,
) -> anyhow::Result<Option<Vec<(String, u64)>>> {
    let mut counts = [0u64; 4];
    for row in rows_listed_under(index, parent_id)? {
        counts[index.kind(row)? as usize] += 1;
    }
    // `EntryKind` is in the order of the kind names.
    let kinds = [
        EntryKind::Dir,
        EntryKind::File,
        EntryKind::Symlink,
        EntryKind::Unallocated,
    ];
    Ok(Some(
        kinds
            .into_iter()
            .zip(counts)
            .filter(|&(_, count)| count > 0)
            .map(|(kind, count)| (kind_name(node_kind(kind)).to_string(), count))
            .collect(),
    ))
}

/// A node's place in the tree.
fn node_row_at(index: &VolumeIndex, row: u32) -> anyhow::Result<NodeRow> {
    Ok(NodeRow {
        nid: index.nid(row)?.to_string(),
        pid: index.query_parent_id(row)?.to_string(),
        name: index.name(row)?.to_string(),
        kind: kind_name(node_kind(index.kind(row)?)).to_string(),
        full_path: index.path(row)?,
    })
}

/// The row of one node id: the first the walk produced when several carry
/// it.
pub fn node_row(index: &VolumeIndex, nid: &str) -> anyhow::Result<Option<NodeRow>> {
    index
        .row_by_nid(nid)?
        .map(|row| node_row_at(index, row))
        .transpose()
}

/// A row by its full path, compared without case.
pub fn node_row_by_path(index: &VolumeIndex, full_path: &str) -> anyhow::Result<Option<NodeRow>> {
    index
        .rows_by_path(&full_path.to_lowercase())?
        .first()
        .map(|&row| node_row_at(index, row))
        .transpose()
}

/// The node id of a metadata address. Path-addressed rows (both words zero)
/// are told apart by their full path, compared without case.
pub fn node_id_for_meta_addr(
    index: &VolumeIndex,
    meta_addr: i64,
    meta_addr_high: i64,
    full_path: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let row = if meta_addr == 0 && meta_addr_high == 0 {
        let Some(full_path) = full_path else {
            return Ok(None);
        };
        index
            .rows_by_path(&full_path.to_lowercase())?
            .first()
            .copied()
    } else {
        // The index keeps the two address words as their unsigned bits.
        index.row_by_meta_addr(
            u64::from_ne_bytes(meta_addr.to_ne_bytes()),
            u64::from_ne_bytes(meta_addr_high.to_ne_bytes()),
        )
    };
    row.map(|row| index.nid(row).map(str::to_string))
        .transpose()
        .map_err(Into::into)
}

/// Whether a live, non-directory row sits anywhere below a listing, found by
/// walking it: deleted rows and what is under deleted directories do not
/// count. Only needed where a directory is listed twice, which the
/// precomputed counts cannot follow.
fn walks_to_a_file(index: &VolumeIndex, start: Listing) -> anyhow::Result<Option<bool>> {
    let mut pending = vec![start];
    let mut visited = HashSet::from([start]);
    while let Some(listing) = pending.pop() {
        for row in index.children(listing.parent()) {
            if index.is_deleted(row)? {
                continue;
            }
            if index.kind(row)? != EntryKind::Dir {
                return Ok(Some(true));
            }
            let Some(below) = walked_listing(index, index.nid(row)?)? else {
                return Ok(None);
            };
            if visited.insert(below) {
                pending.push(below);
            }
        }
    }
    Ok(Some(false))
}

/// Whether anything but (recursively) empty directories lies below a
/// listing.
fn listing_has_file(index: &VolumeIndex, listing: Listing) -> anyhow::Result<Option<bool>> {
    let stats = stats_of(index, listing)?;
    if stats.live_files_below > 0 {
        Ok(Some(true))
    } else if stats.complete {
        Ok(Some(false))
    } else {
        walks_to_a_file(index, listing)
    }
}

/// `Some(true)` when a live, non-directory row sits anywhere below
/// `parent_id`, `Some(false)` when only (recursively) empty directories do,
/// and `None` when the walk did not cover `parent_id`. Deleted rows are
/// ignored, as the browsable tree never lists them.
pub fn subtree_has_file(index: &VolumeIndex, parent_id: &str) -> anyhow::Result<Option<bool>> {
    match walked_listing(index, parent_id)? {
        Some(listing) => listing_has_file(index, listing),
        None => Ok(None),
    }
}

/// [`subtree_has_file`] for many directories; one the index cannot judge is
/// left out of the map.
pub fn subtree_has_files(
    index: &VolumeIndex,
    parent_ids: &[String],
) -> anyhow::Result<HashMap<String, bool>> {
    let mut decided = HashMap::with_capacity(parent_ids.len());
    for parent_id in parent_ids {
        if let Some(has_file) = subtree_has_file(index, parent_id)? {
            decided.insert(parent_id.clone(), has_file);
        }
    }
    Ok(decided)
}

/// The live child directories of a listing whose whole subtree holds no
/// file, as rows.
pub(crate) fn empty_child_dirs(index: &VolumeIndex, listing: Listing) -> anyhow::Result<Vec<u32>> {
    let mut empty = Vec::new();
    for row in index.children(listing.parent()) {
        if !index.is_walked(row)? {
            continue;
        }
        // A directory listed twice shows the counts of the row that holds
        // its children, so the row's own statistics answer for its id.
        let stats = index
            .dir_stats(row)
            .with_context(|| format!("index row {row} has no directory statistics"))?;
        let has_file = if stats.live_files_below > 0 {
            Some(true)
        } else if stats.complete {
            Some(false)
        } else {
            match walked_listing(index, index.nid(row)?)? {
                Some(below) => walks_to_a_file(index, below)?,
                None => None,
            }
        };
        if has_file == Some(false) {
            empty.push(row);
        }
    }
    Ok(empty)
}
