//! One directory's page on a volume index: filter, order and keyset cursor.
//!
//! `directory_query::memory_page` defines the result: directories first,
//! then the chosen column, then node id; a row's path is `/` and its name.
//! This is the same page read off the index columns, so only its rows are
//! rebuilt as nodes.

use anyhow::Context;
use volume_index::{EntryKind, KindSet, Parent, Scope, Sort, SortKey, VolumeIndex};

use super::filters;
use super::lookup::{empty_child_dirs, walked_listing};
use super::node_at;
use crate::core::catalog::directory_query::{
    decode, finish, is_docker_container_root, DirectoryQuery,
};
use crate::core::catalog::filedb::filedb_query::NodePage;
use crate::core::catalog::flat_query::FlatSortKey;

/// The page of `parent` after `cursor`, with `limit` rows; `None` when the
/// walk did not cover `parent`.
pub fn indexed_page(
    index: &VolumeIndex,
    parent: &str,
    query: &DirectoryQuery,
    cursor: Option<&str>,
    limit: usize,
) -> anyhow::Result<Option<NodePage>> {
    let Some(listing) = walked_listing(index, parent)? else {
        return Ok(None);
    };
    let list_filter = &query.filter;
    // A size test says nothing about a directory, so it drops them.
    let sized = list_filter.size_ge.is_some()
        || list_filter.size_le.is_some()
        || list_filter.size_mod.is_some();
    let kinds = sized.then(|| KindSet::ALL.without(EntryKind::Dir));
    // The file category bar judges files only.
    let mut filter = filters::from_flat(list_filter, kinds, KindSet::of(&[EntryKind::File]));
    if query.hides_empty_dirs_under(parent) {
        for row in empty_child_dirs(index, listing)? {
            if !is_docker_container_root(index.nid(row)?) {
                filter.excluded.push(row);
            }
        }
        filter.excluded.sort_unstable();
    }
    let matching = index.select(Scope::Children(listing.parent()), &filter)?;
    let sort = Sort {
        key: match query.sort.unwrap_or(FlatSortKey::Name) {
            // Within one directory a row's path is its name.
            FlatSortKey::Path => SortKey::NameBytes,
            key => filters::sort_key(key),
        },
        descending: query.descending,
        directories_first: true,
    };
    let sorted = index.sorted(&matching, sort)?;
    let start = match decode(cursor)? {
        None => 0,
        Some(cursor) => {
            // The cursor is the last node of the page before: the row of
            // this directory that carries its id.
            let listed_under = listing.parent().map_or(Parent::Root, Parent::Row);
            let mut cursor_row = None;
            for &row in index.rows_by_nid(&cursor.id)? {
                if index.parent(row)? == listed_under {
                    cursor_row = Some(row);
                    break;
                }
            }
            let cursor_row = cursor_row.context("目录已变化，请刷新后重试")?;
            index.position_after(&sorted, sort, cursor_row)?
        }
    };
    let items = sorted
        .iter()
        .skip(start)
        .take(limit.saturating_add(1))
        .map(|&row| node_at(index, row))
        .collect::<anyhow::Result<Vec<_>>>()?;
    finish(items, matching.len(), limit).map(Some)
}
