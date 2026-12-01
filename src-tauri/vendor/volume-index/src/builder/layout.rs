//! Row order: two global sorts, child lists, pre-order numbering.

use std::collections::HashMap;

use rayon::prelude::*;

use super::{timed, BuildStats, ParentGroup, Rows};
use crate::format::{ORPHAN_PARENT, ROOT_PARENT};
use crate::natural::natural_cmp_bytes;

/// Top-level rows listed under a parent id that names no directory of the
/// index, with their subtrees. Groups follow each other, so one ends where
/// the next starts and the last ends with the rows.
pub(super) struct OrphanGroup {
    pub group: u32,
    /// The group's first final row.
    pub start: u32,
}

/// Where every input row goes and how the final rows relate.
pub(super) struct Layout {
    /// Final row to input row.
    pub order: Vec<u32>,
    /// Input row to final row.
    pub new_of_old: Vec<u32>,
    /// By final row: the parent's final row, or a parent marker.
    pub parent: Vec<u32>,
    pub subtree_end: Vec<u32>,
    /// Final rows by (node id, input order): of the rows sharing an id, the
    /// one the walk produced first leads.
    pub by_nid: Vec<u32>,
    /// Final rows by (natural name, node id, parent id, input order).
    pub by_name: Vec<u32>,
    /// By final row; equal names share a rank.
    pub name_rank: Vec<u32>,
    /// By final row; equal node ids share a rank.
    pub nid_rank: Vec<u32>,
    /// First final row after the volume root's own tree.
    pub root_end: u32,
    pub orphans: Vec<OrphanGroup>,
    /// By parent group: the input row of its directory, or a parent marker.
    pub group_parent: Vec<u32>,
    /// Input rows detached from their parent to break a parent cycle, sorted.
    pub cut: Vec<u32>,
}

pub(super) fn lay_out(
    rows: &Rows,
    groups: &[ParentGroup],
    directories: &HashMap<Box<str>, u32>,
    root_key: &str,
    stats: &mut BuildStats,
) -> Layout {
    let count = rows.len();
    let names = &rows.names;
    let nids = &rows.nids;

    // The two global sorts read different columns, so they run side by side.
    let (by_nid_sorted, by_name_sorted) = rayon::join(
        || {
            timed("sort by node id", || {
                let mut by_nid: Vec<u32> = (0..count as u32).collect();
                by_nid.par_sort_unstable_by(|&left, &right| {
                    nids.get(left as usize)
                        .cmp(nids.get(right as usize))
                        .then(left.cmp(&right))
                });
                let ranks = dense_ranks(&by_nid, |left, right| nids.get(left) == nids.get(right));
                (by_nid, ranks)
            })
        },
        || {
            timed("sort by name", || {
                let parent_id = |row: u32| {
                    let group = rows.group.get(row as usize).copied().unwrap_or_default();
                    group_id(groups, group)
                };
                let mut by_name: Vec<u32> = (0..count as u32).collect();
                // Rows equal in name and node id are second names of one node
                // in other directories: the parent id orders them, so the
                // order depends on the rows and not on when they arrived.
                by_name.par_sort_unstable_by(|&left, &right| {
                    natural_cmp_bytes(names.get(left as usize), names.get(right as usize))
                        .then_with(|| nids.get(left as usize).cmp(nids.get(right as usize)))
                        .then_with(|| parent_id(left).cmp(parent_id(right)))
                        .then(left.cmp(&right))
                });
                let ranks =
                    dense_ranks(&by_name, |left, right| names.get(left) == names.get(right));
                (by_name, ranks)
            })
        },
    );
    let (by_nid_old, nid_rank_old) = stats.settle(by_nid_sorted);
    let (by_name_old, name_rank_old) = stats.settle(by_name_sorted);
    let numbering = std::time::Instant::now();

    let group_parent: Vec<u32> = groups
        .iter()
        .map(|group| {
            if &*group.id == root_key {
                ROOT_PARENT
            } else {
                directories
                    .get(&*group.id)
                    .copied()
                    .unwrap_or(ORPHAN_PARENT)
            }
        })
        .collect();
    let mut orphan_groups: Vec<u32> = (0..groups.len() as u32)
        .filter(|&group| group_parent.get(group as usize) == Some(&ORPHAN_PARENT))
        .collect();
    orphan_groups
        .sort_unstable_by(|&left, &right| group_id(groups, left).cmp(group_id(groups, right)));

    // One child list per directory row, one for the volume root (slot `count`)
    // and one per orphan group after it.
    let mut orphan_slot = vec![usize::MAX; groups.len()];
    for (ordinal, &group) in orphan_groups.iter().enumerate() {
        if let Some(slot) = orphan_slot.get_mut(group as usize) {
            *slot = count + 1 + ordinal;
        }
    }
    let slot_of = |row: usize| -> usize {
        let group = rows.group.get(row).copied().unwrap_or_default() as usize;
        match group_parent.get(group).copied().unwrap_or(ORPHAN_PARENT) {
            ROOT_PARENT => count,
            ORPHAN_PARENT => orphan_slot.get(group).copied().unwrap_or(count),
            parent => parent as usize,
        }
    };
    let slots = count + 1 + orphan_groups.len();
    let mut starts = vec![0u32; slots + 1];
    for row in 0..count {
        starts[slot_of(row) + 1] += 1;
    }
    for slot in 1..starts.len() {
        starts[slot] += starts[slot - 1];
    }
    let mut next = starts.clone();
    let mut children = vec![0u32; count];
    // Filling in name order leaves every list sorted by name.
    for &row in &by_name_old {
        let slot = slot_of(row as usize);
        children[next[slot] as usize] = row;
        next[slot] += 1;
    }
    drop(next);
    let list = |slot: usize| &children[starts[slot] as usize..starts[slot + 1] as usize];

    let mut order: Vec<u32> = Vec::with_capacity(count);
    let mut placed = vec![false; count];
    let mut stack: Vec<u32> = Vec::new();
    let mut place = |seeds: &[u32], order: &mut Vec<u32>| {
        stack.extend(seeds.iter().rev());
        while let Some(row) = stack.pop() {
            let index = row as usize;
            if std::mem::replace(&mut placed[index], true) {
                continue;
            }
            order.push(row);
            stack.extend(list(index).iter().rev());
        }
    };
    place(list(count), &mut order);
    let root_end = order.len() as u32;
    let mut orphans = Vec::with_capacity(orphan_groups.len());
    for (ordinal, &group) in orphan_groups.iter().enumerate() {
        let start = order.len() as u32;
        place(list(count + 1 + ordinal), &mut order);
        orphans.push(OrphanGroup { group, start });
    }
    // Whatever is still unplaced sits on a parent cycle (corrupt parent
    // references). Detach the first row of each cycle and place the rest
    // under it, so no row is lost.
    let mut cut = Vec::new();
    if order.len() < count {
        for row in 0..count as u32 {
            // `place` owns the `placed` flags; a row it skips adds nothing.
            let before = order.len();
            place(&[row], &mut order);
            if order.len() > before {
                cut.push(row);
                orphans.push(OrphanGroup {
                    group: rows.group.get(row as usize).copied().unwrap_or_default(),
                    start: before as u32,
                });
            }
        }
    }

    let mut new_of_old = vec![0u32; count];
    for (new, &old) in order.iter().enumerate() {
        new_of_old[old as usize] = new as u32;
    }
    let parent: Vec<u32> = order
        .iter()
        .map(|&old| {
            if cut.binary_search(&old).is_ok() {
                return ORPHAN_PARENT;
            }
            let group = rows.group.get(old as usize).copied().unwrap_or_default();
            match group_parent
                .get(group as usize)
                .copied()
                .unwrap_or(ORPHAN_PARENT)
            {
                marker @ (ROOT_PARENT | ORPHAN_PARENT) => marker,
                parent => new_of_old[parent as usize],
            }
        })
        .collect();
    let mut sizes = vec![1u32; count];
    for row in (0..count).rev() {
        let above = parent[row];
        if above < ORPHAN_PARENT {
            let size = sizes[row];
            sizes[above as usize] += size;
        }
    }
    let subtree_end: Vec<u32> = sizes
        .iter()
        .enumerate()
        .map(|(row, &size)| row as u32 + size)
        .collect();

    let layout = Layout {
        by_nid: by_nid_old
            .iter()
            .map(|&old| new_of_old[old as usize])
            .collect(),
        by_name: by_name_old
            .iter()
            .map(|&old| new_of_old[old as usize])
            .collect(),
        name_rank: order
            .iter()
            .map(|&old| rank_of(&name_rank_old, old))
            .collect(),
        nid_rank: order
            .iter()
            .map(|&old| rank_of(&nid_rank_old, old))
            .collect(),
        order,
        new_of_old,
        parent,
        subtree_end,
        root_end,
        orphans,
        group_parent,
        cut,
    };
    stats
        .tasks
        .push(("child lists and pre-order numbering", numbering.elapsed()));
    layout
}

fn rank_of(ranks: &[u32], row: u32) -> u32 {
    ranks.get(row as usize).copied().unwrap_or_default()
}

fn group_id(groups: &[ParentGroup], group: u32) -> &str {
    groups.get(group as usize).map_or("", |group| &*group.id)
}

/// Ranks for rows already in order: rows that are `same` as their predecessor
/// share its rank.
fn dense_ranks(sorted: &[u32], same: impl Fn(usize, usize) -> bool) -> Vec<u32> {
    let mut ranks = vec![0u32; sorted.len()];
    let mut rank = 0u32;
    let mut previous: Option<u32> = None;
    for &row in sorted {
        if previous.is_some_and(|previous| !same(previous as usize, row as usize)) {
            rank += 1;
        }
        if let Some(slot) = ranks.get_mut(row as usize) {
            *slot = rank;
        }
        previous = Some(row);
    }
    ranks
}
