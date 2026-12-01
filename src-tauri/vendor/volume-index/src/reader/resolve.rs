//! Finding rows by path.
//!
//! Paths are not stored, so a path is resolved the way it was built: one
//! component at a time down the tree, through the order that finds a child
//! by its lowercase name. Rows whose path does not follow their name have
//! their text in the exception table, which is consulted beside it.

use std::ops::Range;

use super::sections::typed;
use super::VolumeIndex;
use crate::error::IndexError;
use crate::format::{flag, PATH_ABSOLUTE, PATH_TAIL, ROOT_PARENT};

impl VolumeIndex {
    /// The directory rows among `rows`, ascending.
    pub fn directories_in(&self, rows: Range<u32>) -> &[u32] {
        let directories = self.u32s(self.spans.dir_rows);
        let start = directories.partition_point(|&row| row < rows.start);
        let end = directories.partition_point(|&row| row < rows.end);
        directories.get(start..end).unwrap_or_default()
    }

    /// Every row whose lowercase path within the volume is `path_low`,
    /// ascending. Several rows share a path when names differ in case only,
    /// or when a deleted entry and the live one that replaced it are both
    /// listed.
    pub fn rows_by_path(&self, path_low: &str) -> Result<Vec<u32>, IndexError> {
        let mut found = Vec::new();
        // Where a resolution starts: a parent and the path left below it.
        let mut pending: Vec<(Option<u32>, &str)> = Vec::new();
        if let Some(rest) = path_low.strip_prefix('/') {
            pending.push((None, rest));
        }
        // A row storing a whole path starts a tree of paths of its own.
        let kinds: &[u8] = typed(self.bytes(), self.spans.path_kinds);
        let exception_rows = self.u32s(self.spans.path_rows);
        let texts = self.strings(self.spans.paths)?;
        for (at, (&row, &kind)) in exception_rows.iter().zip(kinds).enumerate() {
            if kind != PATH_ABSOLUTE {
                continue;
            }
            let whole = texts.str_of(at)?.to_lowercase();
            if whole == path_low {
                found.push(row);
            } else if let Some(rest) = path_low
                .strip_prefix(whole.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
            {
                pending.push((Some(row), rest));
            }
        }

        let flags: &[u16] = typed(self.bytes(), self.spans.flags);
        let parents = self.u32s(self.spans.parent);
        while let Some((parent, rest)) = pending.pop() {
            // `row` continues the path with `taken` bytes of `rest`: it is
            // the row looked for when nothing is left, else what is left
            // after the next `/` is resolved below it.
            let mut step = |row: u32, taken: usize| match rest.get(taken..) {
                Some("") | None => found.push(row),
                Some(left) => {
                    if let Some(below) = left.strip_prefix('/') {
                        pending.push((Some(row), below));
                    }
                }
            };
            // Children named like the start of what is left, unless their
            // path says otherwise. A name may hold a `/` itself, so every
            // component boundary is tried.
            let boundaries = rest
                .match_indices('/')
                .map(|(at, _)| at)
                .chain([rest.len()]);
            for end in boundaries {
                let name = rest.get(..end).unwrap_or_default();
                for &row in self.children_by_name(parent, name)? {
                    let plain = flags
                        .get(row as usize)
                        .is_some_and(|row_flags| row_flags & flag::HAS_PATH_EXCEPTION == 0);
                    if plain {
                        step(row, end);
                    }
                }
            }
            // Children whose path goes on with text of their own instead of
            // their name.
            let below_parent = match parent {
                Some(parent) => self.subtree(parent),
                None => self.rooted_rows(),
            };
            let first = exception_rows.partition_point(|&row| row < below_parent.start);
            let parent_value = parent.unwrap_or(ROOT_PARENT);
            for (offset, &row) in exception_rows
                .get(first..)
                .unwrap_or_default()
                .iter()
                .enumerate()
                .take_while(|&(_, &row)| row < below_parent.end)
            {
                let at = first + offset;
                if kinds.get(at) != Some(&PATH_TAIL)
                    || parents.get(row as usize) != Some(&parent_value)
                {
                    continue;
                }
                let tail = texts.str_of(at)?.to_lowercase();
                let continues = rest
                    .strip_prefix(tail.as_str())
                    .is_some_and(|left| left.is_empty() || left.starts_with('/'));
                if continues {
                    step(row, tail.len());
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        Ok(found)
    }
}
