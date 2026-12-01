//! Catalog filters and sort keys in the terms of the index engine.
//!
//! The engine tests columns; the catalog's filters are written against
//! nodes (`flat_query::node_filter_keeps` is their definition). Each
//! function here spells one of them as column tests with the same outcome.

use volume_index::{
    EntryKind, ExtensionRule, Filter, KindRule, KindSet, NameRule, PathRule, Sort, SortKey,
    TimeField, TimeSource, TimeWindow,
};

use crate::core::catalog::filedb::filedb_query::FileFilter;
use crate::core::catalog::flat_query::{
    kind_labels, FlatFileFilter, FlatSort, FlatSortKey, FlatTimeRange,
    UNALLOCATED_SPAN_ID_PREFIXES, UNALLOCATED_SPAN_LABELS,
};
use crate::core::filesystem::meta_addr::{IS_DELETE_DELETED, IS_DELETE_LIVE};
use crate::core::filesystem::tree::fs_tree::NodeKind;

/// The index's kind of a node kind.
pub(super) fn entry_kind(kind: NodeKind) -> EntryKind {
    match kind {
        NodeKind::Dir => EntryKind::Dir,
        NodeKind::File => EntryKind::File,
        NodeKind::Symlink => EntryKind::Symlink,
        NodeKind::Unallocated => EntryKind::Unallocated,
    }
}

/// The node kind of an index kind.
pub(super) fn node_kind(kind: EntryKind) -> NodeKind {
    match kind {
        EntryKind::Dir => NodeKind::Dir,
        EntryKind::File => NodeKind::File,
        EntryKind::Symlink => NodeKind::Symlink,
        EntryKind::Unallocated => NodeKind::Unallocated,
    }
}

/// A normalized list filter as column tests. `kinds` limits the rows by
/// kind; the file category bar (`extensions` / `other_category_exts`) only
/// judges rows of `category_kinds`.
pub(super) fn from_flat(
    filter: &FlatFileFilter,
    kinds: Option<KindSet>,
    category_kinds: KindSet,
) -> Filter {
    let window = |source: TimeSource, range: &Option<FlatTimeRange>| {
        range.as_ref().map(|range| TimeWindow {
            source,
            from: range.from.clone(),
            to: range.to.clone(),
        })
    };
    let has_category = !filter.extensions.is_empty() || !filter.other_category_exts.is_empty();
    Filter {
        kinds,
        deleted: filter.deleted,
        size_min: filter.size_ge,
        size_max: filter.size_le,
        size_modulo: filter
            .size_mod
            .as_ref()
            .map(|modulo| (modulo.divisor, modulo.remainder)),
        times: [
            window(TimeSource::CreatedOrBirth, &filter.time_created),
            window(
                TimeSource::Field(TimeField::Accessed),
                &filter.time_accessed,
            ),
            window(
                TimeSource::Field(TimeField::Modified),
                &filter.time_modified,
            ),
        ]
        .into_iter()
        .flatten()
        .collect(),
        extensions: has_category.then(|| ExtensionRule {
            include: filter.extensions.clone(),
            other_than: filter.other_category_exts.clone(),
            applies_to: category_kinds,
        }),
        extension_contains: filter.ext_query.clone(),
        kind_rule: filter.kind_query.as_deref().map(|query| {
            let keeps = |(chinese, english): (&str, &str)| {
                chinese.contains(query) || english.contains(query)
            };
            KindRule {
                // In the order of `EntryKind`.
                keep: [
                    NodeKind::Dir,
                    NodeKind::File,
                    NodeKind::Symlink,
                    NodeKind::Unallocated,
                ]
                .map(|kind| keeps(kind_labels(kind))),
                id_prefixes: UNALLOCATED_SPAN_ID_PREFIXES.map(String::from).to_vec(),
                keep_prefixed: keeps(UNALLOCATED_SPAN_LABELS),
            }
        }),
        names: filter
            .name_query
            .iter()
            .map(|query| {
                if query.contains(['*', '?']) {
                    NameRule::Wildcard(query.clone())
                } else {
                    NameRule::Contains(query.clone())
                }
            })
            .collect(),
        keyword: filter.keyword.clone(),
        paths: filter
            .path_query
            .iter()
            .map(|query| {
                if query.starts_with('/') {
                    PathRule::Under(query.clone())
                } else {
                    PathRule::Contains(query.clone())
                }
            })
            .collect(),
        link_contains: filter.link_query.clone(),
        inode_contains: filter.inode_query.clone(),
        excluded: Vec::new(),
    }
}

/// The engine's sort key of a list column.
pub(super) fn sort_key(key: FlatSortKey) -> SortKey {
    match key {
        FlatSortKey::Kind => SortKey::Kind,
        FlatSortKey::Name => SortKey::Name,
        FlatSortKey::Ext => SortKey::Extension,
        FlatSortKey::Size => SortKey::Size,
        FlatSortKey::Created => SortKey::Time(TimeSource::CreatedOrBirth),
        FlatSortKey::Accessed => SortKey::Time(TimeSource::Field(TimeField::Accessed)),
        FlatSortKey::Modified => SortKey::Time(TimeSource::Field(TimeField::Modified)),
        FlatSortKey::Link => SortKey::LinkTarget,
        FlatSortKey::Inode => SortKey::Inode,
        FlatSortKey::Path => SortKey::Path,
        FlatSortKey::Deleted => SortKey::Deleted,
    }
}

/// The order of a flat listing: what `FlatSort::compare` gives.
pub(super) fn flat_sort(sort: FlatSort) -> Sort {
    Sort {
        key: sort.key.map_or(SortKey::KindThenName, sort_key),
        descending: sort.desc && sort.key.is_some(),
        directories_first: false,
    }
}

/// A normalized generic filter as column tests; `None` when it can match no
/// row at all.
pub(super) fn from_file_filter(filter: &FileFilter) -> Option<Filter> {
    let mut tests = Filter::default();
    if let Some(prefix) = filter
        .name_prefix
        .as_deref()
        .filter(|prefix| !prefix.is_empty())
    {
        tests.names.push(NameRule::StartsWith(prefix.to_string()));
    }
    if let Some(needle) = &filter.name_contains {
        tests.names.push(NameRule::Contains(needle.clone()));
    }
    if let Some(pattern) = &filter.name_glob {
        tests.names.push(NameRule::Glob(pattern.clone()));
    }
    if let Some(prefix) = filter
        .path_prefix
        .as_deref()
        .filter(|prefix| !prefix.is_empty())
    {
        tests.paths.push(PathRule::StartsWith(prefix.to_string()));
    }
    if let Some(needle) = &filter.path_contains {
        tests.paths.push(PathRule::Contains(needle.clone()));
    }
    if !filter.extensions.is_empty() {
        // A row without an extension is in no list of extensions.
        let include: Vec<String> = filter
            .extensions
            .iter()
            .filter(|extension| !extension.is_empty())
            .cloned()
            .collect();
        if include.is_empty() {
            return None;
        }
        tests.extensions = Some(ExtensionRule {
            include,
            other_than: Vec::new(),
            applies_to: KindSet::ALL,
        });
    }
    if !filter.kinds.is_empty() {
        let kinds = filter
            .kinds
            .iter()
            .fold(KindSet::NONE, |set, kind| match kind.as_str() {
                "dir" => set.with(EntryKind::Dir),
                "file" => set.with(EntryKind::File),
                "symlink" => set.with(EntryKind::Symlink),
                "unallocated" => set.with(EntryKind::Unallocated),
                _ => set,
            });
        tests.kinds = Some(kinds);
    }
    if let Some(bound) = filter.min_size {
        tests.size_min = u64::try_from(bound).ok().filter(|&bound| bound > 0);
    }
    if let Some(bound) = filter.max_size {
        // No size is below zero.
        tests.size_max = Some(u64::try_from(bound).ok()?);
    }
    tests.deleted = match filter.is_delete {
        None => None,
        Some(IS_DELETE_DELETED) => Some(true),
        Some(IS_DELETE_LIVE) => Some(false),
        Some(_) => return None,
    };
    Some(tests)
}
