//! `path_rank`: where each row's full path sorts among all paths, bytewise.
//!
//! Pre-order is not path order. `/a.txt` sorts before `/a/x` (`.` is below
//! `/`), yet the directory `a` and its whole subtree precede the file `a.txt`
//! in pre-order. Path order still follows the tree: within one directory the
//! rows sort by their last path component, and a subtree sorts where its
//! directory's component followed by `/` would.

use std::cmp::Ordering;

use rayon::prelude::*;

use super::PathException;
use crate::format::{flag, ORPHAN_PARENT};
use crate::strings::StringColumn;

/// One sortable thing in a directory: a row itself, or everything below it.
/// It carries the row's path component, so sorting a directory reads nothing
/// but its own items.
#[derive(Clone, Copy)]
struct Item<'a> {
    tail: &'a [u8],
    row: u32,
    subtree: bool,
}

impl Item<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        compare_components(self.tail, self.subtree, other.tail, other.subtree)
            .then(self.row.cmp(&other.row))
    }
}

/// A directory being ranked. Its sorted items start at `start` of the shared
/// item list; `next` is the first one not ranked yet.
struct Frame {
    start: usize,
    next: usize,
}

/// By row: the rank of its path; rows with the same path share a rank.
/// `paths` is sorted by row and `flags` marks the rows it lists.
pub(super) fn path_ranks<'a>(
    parent: &[u32],
    subtree_end: &[u32],
    root_end: u32,
    flags: &[u16],
    names: &'a StringColumn,
    paths: &'a [PathException],
) -> Vec<u32> {
    if paths.iter().any(|exception| exception.absolute) {
        // A whole path stored for a row says nothing about where the row's
        // directory sorts, so the tree cannot order it.
        return ranks_from_whole_paths(parent, flags, names, paths);
    }
    let end_of = |row: u32| subtree_end.get(row as usize).copied().unwrap_or(row + 1);
    // Appends the items of the rows listed directly in `first..end`.
    let list_into = |items: &mut Vec<Item<'a>>, first: u32, end: u32| {
        let mut child = first;
        while child < end {
            let tail: &'a [u8] = match exception_of(child, flags, paths) {
                Some(exception) => exception.text.as_bytes(),
                None => names.get(child as usize),
            };
            let after = end_of(child).max(child + 1);
            items.push(Item {
                tail,
                row: child,
                subtree: false,
            });
            if after > child + 1 {
                items.push(Item {
                    tail,
                    row: child,
                    subtree: true,
                });
            }
            child = after;
        }
    };

    let mut ranks = vec![0u32; parent.len()];
    let mut next_rank = 0u32;
    // The items of the directories on the way down, one directory after
    // another: the innermost directory's items are the last ones.
    let mut items: Vec<Item<'a>> = Vec::new();
    list_into(&mut items, 0, root_end);
    items.par_sort_unstable_by(Item::compare);
    let mut open = vec![Frame { start: 0, next: 0 }];
    while let Some(frame) = open.last_mut() {
        let Some(&item) = items.get(frame.next) else {
            items.truncate(frame.start);
            open.pop();
            continue;
        };
        if !item.subtree {
            // Equal components within one directory are equal paths.
            let repeats = frame.next > frame.start
                && items
                    .get(frame.next - 1)
                    .is_some_and(|before| !before.subtree && before.tail == item.tail);
            if !repeats {
                next_rank += 1;
            }
            if let Some(rank) = ranks.get_mut(item.row as usize) {
                *rank = next_rank - 1;
            }
            frame.next += 1;
            continue;
        }
        // Directories with the same component share one path prefix, so
        // their children sort as one directory. The children go after this
        // directory's own items, which end at `below`.
        let below = items.len();
        let mut run_end = frame.next;
        while run_end < below {
            let Some(&other) = items.get(run_end) else {
                break;
            };
            if !other.subtree || other.tail != item.tail {
                break;
            }
            list_into(&mut items, other.row + 1, end_of(other.row));
            run_end += 1;
        }
        frame.next = run_end;
        if let Some(listed) = items.get_mut(below..) {
            listed.par_sort_unstable_by(Item::compare);
        }
        open.push(Frame {
            start: below,
            next: below,
        });
    }
    ranks
}

/// The path exception of `row`, if it has one.
fn exception_of<'a>(
    row: u32,
    flags: &[u16],
    paths: &'a [PathException],
) -> Option<&'a PathException> {
    let marked = flags
        .get(row as usize)
        .is_some_and(|&row_flags| row_flags & flag::HAS_PATH_EXCEPTION != 0);
    if !marked {
        return None;
    }
    paths
        .binary_search_by_key(&row, |exception| exception.row)
        .ok()
        .and_then(|at| paths.get(at))
}

/// Compares two path components, each optionally followed by the `/` that
/// leads into its subtree.
fn compare_components(
    left: &[u8],
    left_subtree: bool,
    right: &[u8],
    right_subtree: bool,
) -> Ordering {
    if !left_subtree && !right_subtree {
        return left.cmp(right);
    }
    let shared = left.len().min(right.len());
    left[..shared].cmp(&right[..shared]).then_with(|| {
        // One component ended; what follows the shared part decides.
        rest(left, shared, left_subtree).cmp(rest(right, shared, right_subtree))
    })
}

/// A component from byte `from` on, then the `/` into its subtree.
fn rest(component: &[u8], from: usize, subtree: bool) -> impl Iterator<Item = u8> + '_ {
    component
        .get(from..)
        .unwrap_or_default()
        .iter()
        .copied()
        .chain(subtree.then_some(b'/'))
}

/// The slow, always-right way: build every path and sort them.
fn ranks_from_whole_paths(
    parent: &[u32],
    flags: &[u16],
    names: &StringColumn,
    exceptions: &[PathException],
) -> Vec<u32> {
    let mut paths: Vec<Vec<u8>> = Vec::with_capacity(parent.len());
    for (row, &above) in parent.iter().enumerate() {
        let exception = exception_of(row as u32, flags, exceptions);
        let path = match exception {
            Some(whole) if whole.absolute => whole.text.as_bytes().to_vec(),
            _ => {
                // Pre-order puts a parent before its children.
                let mut path = if above < ORPHAN_PARENT {
                    paths.get(above as usize).cloned().unwrap_or_default()
                } else {
                    Vec::new()
                };
                path.push(b'/');
                path.extend_from_slice(
                    exception.map_or_else(|| names.get(row), |tail| tail.text.as_bytes()),
                );
                path
            }
        };
        paths.push(path);
    }
    let mut sorted: Vec<u32> = (0..parent.len() as u32).collect();
    sorted.par_sort_unstable_by(|&left, &right| {
        paths[left as usize]
            .cmp(&paths[right as usize])
            .then(left.cmp(&right))
    });
    let mut ranks = vec![0u32; parent.len()];
    let mut rank = 0u32;
    let mut previous: Option<u32> = None;
    for &row in &sorted {
        if previous.is_some_and(|previous| paths[previous as usize] != paths[row as usize]) {
            rank += 1;
        }
        ranks[row as usize] = rank;
        previous = Some(row);
    }
    ranks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subtree_sorts_after_names_that_extend_its_directory_with_low_bytes() {
        for (left, left_subtree, right, right_subtree, expected) in [
            (&b"a"[..], false, &b"a.txt"[..], false, Ordering::Less),
            (b"a.txt", false, b"a", true, Ordering::Less),
            (b"a", true, b"ab", false, Ordering::Less),
            (b"a b", true, b"a", true, Ordering::Less),
            (b"a", false, b"a", true, Ordering::Less),
            (b"a", true, b"a", true, Ordering::Equal),
            (b"b", false, b"a", true, Ordering::Greater),
            (b"a", true, b"a/", false, Ordering::Equal),
            (b"a", true, b"a/b", false, Ordering::Less),
            (b"a0", false, b"a", true, Ordering::Greater),
        ] {
            assert_eq!(
                compare_components(left, left_subtree, right, right_subtree),
                expected,
                "{left:?} {left_subtree} vs {right:?} {right_subtree}"
            );
            assert_eq!(
                compare_components(right, right_subtree, left, left_subtree),
                expected.reverse(),
                "{right:?} {right_subtree} vs {left:?} {left_subtree}"
            );
        }
    }
}
