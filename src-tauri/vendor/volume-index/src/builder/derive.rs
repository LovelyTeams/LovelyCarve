//! From laid-out rows to the final columns of the file.

use std::borrow::Cow;
use std::collections::HashSet;

use rayon::prelude::*;

use super::layout::Layout;
use super::{
    lookup, path_rank, timed, BuildStats, BuiltIndex, IndexBuilder, ParentGroup, PathException,
    PhaseClock, Rows, TextException, TimeException, UnreadableDirectory,
};
use crate::entry::IndexSummary;
use crate::error::IndexError;
use crate::format::{flag, ORPHAN_PARENT, PATH_ABSOLUTE, PATH_TAIL, ROOT_PARENT, TIME_NONE};
use crate::strings::StringColumn;
use crate::timestamp::{self, ColumnRule, RuleTally, Shape};

pub(super) fn derive(
    builder: IndexBuilder,
    layout: Layout,
    truncated: bool,
    cancelled: &dyn Fn() -> bool,
    mut stats: BuildStats,
) -> Result<BuiltIndex, IndexError> {
    let mut clock = PhaseClock::start();
    let IndexBuilder {
        identity,
        rows,
        groups,
        directories,
        unlisted,
        unreadable,
        links,
        parent_ids,
        mut paths,
        mut times,
        ..
    } = builder;
    let count = rows.len();

    // The exception lists are settled in input-row terms while every column
    // moves to the final row order. The columns are independent of each other
    // and of the lists, so all of it runs side by side.
    let order = &layout.order;
    let ((settled_paths, time_rules), (fixed_first, (fixed_second, (name_columns, nids)))) =
        rayon::join(
            || {
                rayon::join(
                    || {
                        timed("check paths against the parent chain", || {
                            settle_paths(&rows, &groups, &layout, &mut paths);
                        })
                    },
                    || {
                        timed("pick timestamp spellings", || {
                            settle_time_rules(&rows, &mut times)
                        })
                    },
                )
            },
            || {
                rayon::join(
                    || {
                        timed("reorder flags, sizes and inodes", || {
                            (
                                permuted(&rows.flags, order),
                                permuted(&rows.size, order),
                                permuted(&rows.inode, order),
                            )
                        })
                    },
                    || {
                        rayon::join(
                            || {
                                timed("reorder addresses and timestamps", || {
                                    (
                                        permuted(&rows.meta_addr, order),
                                        permuted(&rows.meta_addr_high, order),
                                        rows.times.each_ref().map(|column| {
                                            column
                                                .iter()
                                                .any(|&value| value != TIME_NONE)
                                                .then(|| permuted(column, order))
                                        }),
                                    )
                                })
                            },
                            || {
                                rayon::join(
                                    || {
                                        timed("reorder names and lowercase them", || {
                                            let names = rows.names.permuted(order);
                                            let names_low = lowercase_names(&names);
                                            (names, names_low)
                                        })
                                    },
                                    || timed("reorder node ids", || rows.nids.permuted(order)),
                                )
                            },
                        )
                    },
                )
            },
        );
    stats.settle(settled_paths);
    let time_rules = stats.settle(time_rules);
    let (mut flags, size, inode) = stats.settle(fixed_first);
    let (meta_addr, meta_addr_high, time_columns) = stats.settle(fixed_second);
    let (names, names_low) = stats.settle(name_columns);
    let nids = stats.settle(nids);
    drop(rows);
    clock.lap("reorder columns and lowercase names", &mut stats);
    if cancelled() {
        return Err(IndexError::Cancelled);
    }

    let remap = |row: u32| {
        layout
            .new_of_old
            .get(row as usize)
            .copied()
            .unwrap_or_default()
    };
    let (link_rows, link_texts) = text_exceptions(links, &remap);
    let (parent_id_rows, parent_id_texts) = text_exceptions(parent_ids, &remap);
    for exception in &mut paths {
        exception.row = remap(exception.row);
    }
    paths.sort_unstable_by_key(|exception| exception.row);
    for exception in &mut times {
        exception.row = remap(exception.row);
    }
    times.sort_unstable_by_key(|exception| (exception.row, exception.field));
    for row_flags in &mut flags {
        *row_flags &= !(flag::HAS_PATH_EXCEPTION | flag::HAS_TIME_EXCEPTION);
    }
    for exception in &paths {
        if let Some(row_flags) = flags.get_mut(exception.row as usize) {
            *row_flags |= flag::HAS_PATH_EXCEPTION;
        }
    }
    for exception in &times {
        if let Some(row_flags) = flags.get_mut(exception.row as usize) {
            *row_flags |= flag::HAS_TIME_EXCEPTION;
        }
    }
    let root_walked = !unlisted.contains(&*identity.volume_key);
    clear_walked(&mut flags, &layout.by_nid, &nids, &unlisted);

    // The lookup sections only read the columns, so they are built side by
    // side as well.
    let directory_sections = || {
        let dir_rows = lookup::directory_rows(&flags);
        // The row a directory's children hang under: the first input row
        // carrying its node id.
        let canonical: Vec<u32> = dir_rows
            .iter()
            .map(|&row| {
                std::str::from_utf8(nids.get(row as usize))
                    .ok()
                    .and_then(|nid| directories.get(nid))
                    .map_or(row, |&input_row| remap(input_row))
            })
            .collect();
        let stats = lookup::directories(&flags, &layout.parent, &dir_rows, &canonical, root_walked);
        (dir_rows, stats)
    };
    let ((extensions, by_meta), (by_child, (directory_sections, path_rank))) = rayon::join(
        || {
            rayon::join(
                || {
                    timed("extension dictionary", || {
                        lookup::extensions(&flags, &names)
                    })
                },
                || {
                    timed("address order", || {
                        lookup::by_meta(&meta_addr, &meta_addr_high)
                    })
                },
            )
        },
        || {
            rayon::join(
                || {
                    timed("child name order", || {
                        lookup::by_child(&layout.parent, &names_low)
                    })
                },
                || {
                    rayon::join(
                        || timed("directory statistics", directory_sections),
                        || {
                            timed("path order", || {
                                path_rank::path_ranks(
                                    &layout.parent,
                                    &layout.subtree_end,
                                    layout.root_end,
                                    &flags,
                                    &names,
                                    &paths,
                                )
                            })
                        },
                    )
                },
            )
        },
    );
    let extensions = stats.settle(extensions);
    let by_meta = stats.settle(by_meta);
    let by_child = stats.settle(by_child);
    let (dir_rows, directory_stats) = stats.settle(directory_sections);
    let path_rank = stats.settle(path_rank);
    clock.lap(
        "lookup sections, directory statistics and path order",
        &mut stats,
    );
    if cancelled() {
        return Err(IndexError::Cancelled);
    }

    let mut path_rows = Vec::with_capacity(paths.len());
    let mut path_kinds = Vec::with_capacity(paths.len());
    let mut path_texts = StringColumn::default();
    for exception in &paths {
        path_rows.push(exception.row);
        path_kinds.push(if exception.absolute {
            PATH_ABSOLUTE
        } else {
            PATH_TAIL
        });
        path_texts.push(exception.text.as_bytes());
    }
    let mut time_keys = Vec::with_capacity(times.len());
    let mut time_texts = StringColumn::default();
    for exception in &times {
        time_keys.push(time_key(exception.row, exception.field));
        time_texts.push(exception.text.as_bytes());
    }
    let mut orphan_starts = Vec::with_capacity(layout.orphans.len() + 1);
    let mut orphan_ids = StringColumn::default();
    for orphan in &layout.orphans {
        orphan_starts.push(orphan.start);
        let id = groups
            .get(orphan.group as usize)
            .map_or("", |group| &*group.id);
        orphan_ids.push(id.as_bytes());
    }
    if !layout.orphans.is_empty() {
        orphan_starts.push(count as u32);
    }

    let Layout {
        parent,
        subtree_end,
        by_nid,
        by_name,
        name_rank,
        nid_rank,
        root_end,
        ..
    } = layout;
    Ok(BuiltIndex {
        identity,
        summary: IndexSummary {
            entry_count: count as u64,
            truncated,
            root_walked,
            dir_count: dir_rows.len() as u64,
            root: directory_stats.root,
        },
        root_end,
        time_rules,
        parent,
        subtree_end,
        flags,
        size,
        times: time_columns,
        inode,
        meta_addr,
        meta_addr_high,
        ext_id: extensions.ids,
        name_rank,
        path_rank,
        nid_rank,
        names,
        names_low,
        nids,
        by_name,
        by_meta,
        by_nid,
        by_child,
        extensions: extensions.names,
        extension_counts: extensions.counts,
        dir_rows,
        dir_children: directory_stats.children,
        dir_deleted_children: directory_stats.deleted_children,
        dir_live_files: directory_stats.live_files,
        dir_flags: directory_stats.flags,
        link_rows,
        links: link_texts,
        parent_id_rows,
        parent_ids: parent_id_texts,
        path_rows,
        path_kinds,
        paths: path_texts,
        time_keys,
        time_texts,
        orphan_starts,
        orphan_ids,
        unreadable: unreadable_texts(unreadable),
        stats,
    })
}

/// Takes the walked flag off every row carrying one of `ids`. `by_nid` lists
/// the rows by node id.
fn clear_walked(flags: &mut [u16], by_nid: &[u32], nids: &StringColumn, ids: &HashSet<Box<str>>) {
    for id in ids {
        let start = by_nid.partition_point(|&row| nids.get(row as usize) < id.as_bytes());
        let same_id = by_nid
            .iter()
            .skip(start)
            .take_while(|&&row| nids.get(row as usize) == id.as_bytes());
        for &row in same_id {
            if let Some(row_flags) = flags.get_mut(row as usize) {
                *row_flags &= !flag::WALKED;
            }
        }
    }
}

/// The unreadable directories in path order, each once, as the strings the
/// file keeps.
fn unreadable_texts(mut unreadable: Vec<UnreadableDirectory>) -> StringColumn {
    unreadable.sort_unstable_by(|left, right| {
        (&left.path, &left.id, &left.error).cmp(&(&right.path, &right.id, &right.error))
    });
    unreadable.dedup_by(|next, kept| next.path == kept.path && next.id == kept.id);
    let mut texts = StringColumn::default();
    for directory in &unreadable {
        texts.push(directory.id.as_bytes());
        texts.push(directory.path.as_bytes());
        texts.push(directory.error.as_bytes());
    }
    texts
}

/// Key of a timestamp exception: the row, then the `TimeField` index.
pub(crate) fn time_key(row: u32, field: u8) -> u64 {
    (u64::from(row) << 3) | u64::from(field)
}

fn permuted<T: Copy + Default>(column: &[T], order: &[u32]) -> Vec<T> {
    order
        .iter()
        .map(|&old| column.get(old as usize).copied().unwrap_or_default())
        .collect()
}

fn lowercase_names(names: &StringColumn) -> StringColumn {
    let mut lowered = StringColumn::with_capacity(names.len(), names.bytes().len());
    let mut scratch: Vec<u8> = Vec::new();
    for row in 0..names.len() {
        let name = names.get(row);
        if name.is_ascii() {
            scratch.clear();
            scratch.extend(name.iter().map(u8::to_ascii_lowercase));
            lowered.push(&scratch);
        } else {
            lowered.push(String::from_utf8_lossy(name).to_lowercase().as_bytes());
        }
    }
    lowered
}

/// Moves exception texts to their final rows, in row order.
fn text_exceptions(
    mut exceptions: Vec<TextException>,
    remap: &dyn Fn(u32) -> u32,
) -> (Vec<u32>, StringColumn) {
    for exception in &mut exceptions {
        exception.row = remap(exception.row);
    }
    exceptions.sort_unstable_by_key(|exception| exception.row);
    let mut rows = Vec::with_capacity(exceptions.len());
    let mut texts = StringColumn::default();
    for exception in &exceptions {
        rows.push(exception.row);
        texts.push(exception.text.as_bytes());
    }
    (rows, texts)
}

/// Makes sure every stored path can be rebuilt from the parent chain.
///
/// `push` checked each row against the parent path its group's first row
/// implied. Here each group's parent path is checked against the path its
/// directory row was actually given. A group that disagrees, a group without
/// a directory and a row cut out of a parent cycle keep whole paths instead.
/// `paths` is in input-row order on entry and on exit.
fn settle_paths(
    rows: &Rows,
    groups: &[ParentGroup],
    layout: &Layout,
    paths: &mut Vec<PathException>,
) {
    let settled = {
        let exception_of = |row: u32| -> Option<&PathException> {
            paths
                .binary_search_by_key(&row, |exception| exception.row)
                .ok()
                .and_then(|at| paths.get(at))
        };
        let given_path = |row: u32| -> String {
            let exception = exception_of(row);
            if let Some(whole) = exception.filter(|exception| exception.absolute) {
                return whole.text.to_string();
            }
            let prefix = rows
                .group
                .get(row as usize)
                .and_then(|&group| groups.get(group as usize))
                .map_or("", |group| &*group.prefix);
            let tail = exception.map_or_else(
                || String::from_utf8_lossy(rows.names.get(row as usize)),
                |exception| Cow::Borrowed(&*exception.text),
            );
            format!("{prefix}/{tail}")
        };
        let detached: Vec<bool> = groups
            .iter()
            .zip(&layout.group_parent)
            .map(|(group, &parent)| match parent {
                ROOT_PARENT => !group.prefix.is_empty(),
                ORPHAN_PARENT => true,
                directory => given_path(directory) != *group.prefix,
            })
            .collect();
        if !detached.contains(&true) && layout.cut.is_empty() {
            return;
        }
        let mut settled = Vec::with_capacity(paths.len());
        for row in 0..rows.len() as u32 {
            let group = rows.group.get(row as usize).copied().unwrap_or_default();
            let detach = detached.get(group as usize).copied().unwrap_or(true)
                || layout.cut.binary_search(&row).is_ok();
            match exception_of(row) {
                Some(exception) if exception.absolute || !detach => settled.push(PathException {
                    row,
                    absolute: exception.absolute,
                    text: exception.text.clone(),
                }),
                _ if detach => settled.push(PathException {
                    row,
                    absolute: true,
                    text: given_path(row).into(),
                }),
                _ => {}
            }
        }
        settled
    };
    *paths = settled;
}

/// Picks each timestamp column's spelling rule and moves the values that do
/// not follow it to the exception list, as text. The five columns are
/// settled side by side.
fn settle_time_rules(rows: &Rows, times: &mut Vec<TimeException>) -> [Option<ColumnRule>; 5] {
    let settled: Vec<(Option<ColumnRule>, Vec<TimeException>)> = (0..5usize)
        .into_par_iter()
        .map(|field| settle_time_column(rows, field))
        .collect();
    let mut rules = [None; 5];
    for (rule_slot, (rule, exceptions)) in rules.iter_mut().zip(settled) {
        *rule_slot = rule;
        times.extend(exceptions);
    }
    rules
}

/// The spelling rule of one timestamp column and the values that need their
/// text kept beside it.
fn settle_time_column(rows: &Rows, field: usize) -> (Option<ColumnRule>, Vec<TimeException>) {
    let values = &rows.times[field];
    let shapes = &rows.time_shapes[field];
    let mut tally = RuleTally::default();
    for (&value, &code) in values.iter().zip(shapes) {
        if let Some(shape) = Shape::from_code(code) {
            tally.record(value, shape);
        }
    }
    let Some(rule) = tally.best() else {
        return (None, Vec::new());
    };
    let mut exceptions = Vec::new();
    for (row, (&value, &code)) in values.iter().zip(shapes).enumerate() {
        let Some(shape) = Shape::from_code(code) else {
            continue;
        };
        if rule.shape_for(value) != shape {
            let mut text = String::new();
            timestamp::format_into(value, shape, &mut text);
            exceptions.push(TimeException {
                row: row as u32,
                field: field as u8,
                text: text.into(),
            });
        }
    }
    (Some(rule), exceptions)
}
