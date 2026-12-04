//! Flat listings on a volume index: every file below a start, filtered,
//! ordered and paged, plus the generic file query.
//!
//! The start is the volume or a live directory; its rows are one contiguous
//! range of the index. Filters see each row's path relative to the start,
//! as `flat_query::flat_filter_keeps` does for the rows of a live walk, and
//! the order is the one `FlatSort::compare` gives, so a window of this
//! listing merges with spliced live rows in `FlatPageAssembler`.
//!
//! The index never descends into deleted directories. The ones in range
//! that list nothing are reported, and the command layer splices their
//! subtrees in live.

use std::collections::BTreeMap;
use std::ops::Range;

use anyhow::Context;
use volume_index::{EntryKind, KindSet, Scope, Sort, SortKey, VolumeIndex};

use super::filters;
use super::lookup::{walked_listing, Listing};
use super::node_at;
use super::types::{
    parent_key, FileFilter, FileHit, FlatExtCounts, FlatIndexPage, FlatPageQuery, MAX_PAGE_SIZE,
};
use super::unreadable::unreadable;
use crate::core::catalog::flat_query::kind_name;
use crate::core::filesystem::meta_addr;
use crate::core::filesystem::tree::fs_tree::FsWalkEntry;

/// What a flat listing covers.
struct FlatStart {
    scope: Scope,
    rows: Range<u32>,
    /// The directory row the paths are relative to; `None` is the volume.
    root: Option<u32>,
}

/// The rows a flat listing of `parent_id` covers and the row its paths are
/// relative to. `None` when the index cannot answer: the start is not in
/// this volume, is no directory, or was never expanded.
fn flat_start(
    index: &VolumeIndex,
    volume_key: &str,
    parent_id: &str,
) -> anyhow::Result<Option<FlatStart>> {
    let key = parent_key(parent_id);
    // The evidence root covers a volume with whatever its walk lacks; a volume
    // asked for itself has to be listed.
    let listing = if key == "root" && volume_key != "root" {
        Some(Listing::Root)
    } else {
        walked_listing(index, key)?
    };
    Ok(listing.map(|listing| match listing {
        Listing::Root => FlatStart {
            scope: Scope::Volume,
            rows: 0..index.row_count(),
            root: None,
        },
        Listing::Directory(row) => FlatStart {
            scope: Scope::Subtree(row),
            rows: index.subtree(row),
            root: Some(row),
        },
    }))
}

/// The deleted directories among `rows` that list nothing, as
/// `(node id, path relative to root)`, ordered by path within the volume and
/// then by id.
fn childless_deleted_dirs(
    index: &VolumeIndex,
    rows: Range<u32>,
    root: Option<u32>,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for &row in index.directories_in(rows) {
        // A directory listed twice shows the counts of the row holding its
        // children, so a second listing of a populated one is not reported.
        let childless = index
            .dir_stats(row)
            .is_some_and(|stats| stats.children == 0);
        if index.is_deleted(row)? && childless {
            found.push((index.path(row)?, index.nid(row)?.to_string(), row));
        }
    }
    found.sort();
    found
        .into_iter()
        .map(|(_, nid, row)| Ok((nid, index.relative_path(row, root)?)))
        .collect()
}

/// One page of the flat listing `query` asks for, or the window the caller
/// merges with other sources.
pub fn flat_page(
    index: &VolumeIndex,
    query: &FlatPageQuery<'_>,
) -> anyhow::Result<Option<FlatIndexPage>> {
    let Some(FlatStart { scope, rows, root }) =
        flat_start(index, query.volume_key, query.parent_id)?
    else {
        return Ok(None);
    };
    let deleted_dirs = childless_deleted_dirs(index, rows, root)?;
    let start = root
        .map(|row| index.nid(row).map(str::to_string))
        .transpose()?;
    let unreadable = unreadable(index, start.as_ref().map(std::slice::from_ref))?;
    let windowed = query.force_window || !deleted_dirs.is_empty();
    let (limit, offset) = if windowed {
        let floor = query
            .window_floor
            .min(query.skip)
            .min(query.skip.saturating_add(query.limit));
        (
            query.skip.saturating_add(query.limit).saturating_sub(floor),
            floor,
        )
    } else {
        (query.limit, query.skip)
    };
    let filter = filters::from_flat(
        query.filter,
        Some(KindSet::of(&[EntryKind::File, EntryKind::Symlink])),
        KindSet::ALL,
    );
    let matching = index.select(scope, &filter)?;
    let page = index.page(&matching, filters::flat_sort(query.sort), offset, limit)?;
    let items = page
        .into_iter()
        .map(|row| {
            Ok(FsWalkEntry {
                node: node_at(index, row)?,
                path: index.relative_path(row, root)?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(Some(FlatIndexPage {
        items,
        total: matching.len() as u64,
        deleted_dirs,
        unreadable,
        windowed,
    }))
}

/// How many files each extension has below `parent_id`. Only files count,
/// as in the category bar; no list filter applies.
pub fn flat_ext_counts(
    index: &VolumeIndex,
    volume_key: &str,
    parent_id: &str,
) -> anyhow::Result<Option<FlatExtCounts>> {
    let Some(FlatStart { rows, root, .. }) = flat_start(index, volume_key, parent_id)? else {
        return Ok(None);
    };
    let deleted_dirs = childless_deleted_dirs(index, rows.clone(), root)?;
    let counts: BTreeMap<String, u64> = index
        .extension_counts_in(rows)?
        .into_iter()
        .map(|(extension, count)| (extension.to_string(), count))
        .collect();
    Ok(Some(FlatExtCounts {
        total: counts.values().sum(),
        counts,
        deleted_dirs,
    }))
}

/// The generic filter path over the whole volume: name, path, extension,
/// size, kind and deletion tests, in natural name order, paged by offset.
pub fn query_files(index: &VolumeIndex, filter: &FileFilter) -> anyhow::Result<Vec<FileHit>> {
    let Some(tests) = filters::from_file_filter(filter) else {
        return Ok(Vec::new());
    };
    let matching = index.select(Scope::Volume, &tests)?;
    let by_name = Sort {
        key: SortKey::Name,
        descending: false,
        directories_first: false,
    };
    let page = index.page(
        &matching,
        by_name,
        filter.offset,
        filter.limit.clamp(1, MAX_PAGE_SIZE),
    )?;
    page.into_iter()
        .map(|row| {
            let entry = index.entry(row)?;
            Ok(FileHit {
                nid: entry.id.to_string(),
                name: entry.name.to_string(),
                full_path: index.path(row)?,
                kind: kind_name(filters::node_kind(entry.kind)).to_string(),
                size: i64::try_from(entry.size).context("file size exceeds the query range")?,
                is_delete: meta_addr::is_delete_value(entry.deleted),
            })
        })
        .collect()
}
