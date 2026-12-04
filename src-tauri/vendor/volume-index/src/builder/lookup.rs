//! The lookup sections: extension dictionary, address order, child name order
//! and per-directory statistics.

use std::collections::HashMap;

use rayon::prelude::*;

use crate::entry::{DirStats, EntryKind};
use crate::format::{flag, DIR_COMPLETE, ORPHAN_PARENT, ROOT_PARENT};
use crate::strings::StringColumn;

/// The extension of a file name as the index counts it: the text after the
/// last dot. A name ending in a dot has none, and neither has a dot-file such
/// as `.gitignore`. The index stores it lowercased.
pub fn extension_of(name: &str) -> Option<&str> {
    let (_, extension) = name.rsplit_once('.')?;
    if extension.is_empty() || (name.starts_with('.') && !name[1..].contains('.')) {
        return None;
    }
    Some(extension)
}

/// The `ext_id` column and its dictionary.
pub(super) struct Extensions {
    /// By row: 1-based position in `names`, 0 for no extension.
    pub ids: Vec<u32>,
    /// Lowercase extensions in byte order, so an id also orders by extension.
    pub names: StringColumn,
    /// Files per id; slot 0 counts files without an extension.
    pub counts: Vec<u32>,
}

pub(super) fn extensions(flags: &[u16], names: &StringColumn) -> Extensions {
    let mut seen: HashMap<Box<str>, u32> = HashMap::new();
    let mut ids = vec![0u32; flags.len()];
    let mut lowered = String::new();
    for (row, (&row_flags, id)) in flags.iter().zip(&mut ids).enumerate() {
        if EntryKind::from_bits(row_flags) == EntryKind::Dir {
            continue;
        }
        let Some(extension) = std::str::from_utf8(names.get(row))
            .ok()
            .and_then(extension_of)
        else {
            continue;
        };
        lowered.clear();
        if extension.is_ascii() {
            lowered.push_str(extension);
            lowered.make_ascii_lowercase();
        } else {
            lowered.push_str(&extension.to_lowercase());
        }
        *id = if let Some(&known) = seen.get(lowered.as_str()) {
            known
        } else {
            let next = seen.len() as u32 + 1;
            seen.insert(lowered.as_str().into(), next);
            next
        };
    }
    let mut sorted: Vec<(&str, u32)> = seen.iter().map(|(text, &id)| (&**text, id)).collect();
    sorted.sort_unstable();
    let mut final_id = vec![0u32; sorted.len() + 1];
    let mut dictionary = StringColumn::default();
    for (position, &(text, first_id)) in sorted.iter().enumerate() {
        if let Some(slot) = final_id.get_mut(first_id as usize) {
            *slot = position as u32 + 1;
        }
        dictionary.push(text.as_bytes());
    }
    let mut counts = vec![0u32; sorted.len() + 1];
    for (&row_flags, id) in flags.iter().zip(&mut ids) {
        *id = final_id.get(*id as usize).copied().unwrap_or_default();
        if EntryKind::from_bits(row_flags) == EntryKind::File {
            if let Some(count) = counts.get_mut(*id as usize) {
                *count += 1;
            }
        }
    }
    Extensions {
        ids,
        names: dictionary,
        counts,
    }
}

/// Rows ordered by (metadata address, sub-structure word, row).
pub(super) fn by_meta(meta_addr: &[u64], meta_addr_high: &[u64]) -> Vec<u32> {
    let mut keyed: Vec<(u64, u64, u32)> = meta_addr
        .iter()
        .zip(meta_addr_high)
        .zip(0u32..)
        .map(|((&address, &high), row)| (address, high, row))
        .collect();
    keyed.par_sort_unstable();
    keyed.into_iter().map(|(_, _, row)| row).collect()
}

/// Rows ordered by (parent, lowercase name, row): a binary search finds the
/// children of a directory with a given name, lowest row first. The parent
/// markers sort as the numbers they are, after every directory row.
///
/// Rows are grouped by parent first, then every group is sorted on its own:
/// a directory's rows are compared with each other only.
pub(super) fn by_child(parent: &[u32], names_low: &StringColumn) -> Vec<u32> {
    let count = parent.len();
    // One group per directory row, then the rows under unknown parents, then
    // the top level: the order of the parent values themselves.
    let group_of = |above: u32| match above {
        ROOT_PARENT => count + 1,
        ORPHAN_PARENT => count,
        row => (row as usize).min(count),
    };
    let mut next = vec![0u32; count + 3];
    for &above in parent {
        next[group_of(above) + 1] += 1;
    }
    for group in 1..next.len() {
        next[group] += next[group - 1];
    }
    let mut order = vec![0u32; count];
    for (row, &above) in parent.iter().enumerate() {
        let slot = &mut next[group_of(above)];
        order[*slot as usize] = row as u32;
        *slot += 1;
    }
    drop(next);

    let by_name = |left: &u32, right: &u32| {
        names_low
            .get(*left as usize)
            .cmp(names_low.get(*right as usize))
            .then(left.cmp(right))
    };
    order
        .par_chunk_by_mut(|&left, &right| parent[left as usize] == parent[right as usize])
        .for_each(|group| {
            // Rayon sorts a short slice on the calling thread.
            group.par_sort_unstable_by(by_name);
        });
    order
}

/// Every directory row, ascending.
pub(super) fn directory_rows(flags: &[u16]) -> Vec<u32> {
    flags
        .iter()
        .zip(0u32..)
        .filter(|(&row_flags, _)| EntryKind::from_bits(row_flags) == EntryKind::Dir)
        .map(|(_, row)| row)
        .collect()
}

/// The directory sections, aligned with the directory rows, and the volume
/// root's own statistics.
pub(super) struct Directories {
    pub children: Vec<u32>,
    pub deleted_children: Vec<u32>,
    pub live_files: Vec<u32>,
    pub flags: Vec<u8>,
    pub root: DirStats,
}

/// Counts children and live files below every directory in one pass from the
/// last row to the first; pre-order puts a directory's whole subtree after it.
///
/// "Live files below" follows live directories only: a deleted entry and
/// everything under a deleted directory do not count. A directory is complete
/// when the walk listed it and every live directory below it; `root_walked`
/// says so of the top level itself. `canonical` gives, per directory row, the
/// row its node id resolves to; a second row with the same id stands for the
/// same directory and reports its numbers.
pub(super) fn directories(
    flags: &[u16],
    parent: &[u32],
    dir_rows: &[u32],
    canonical: &[u32],
    root_walked: bool,
) -> Directories {
    let count = flags.len();
    let mut children = vec![0u32; count];
    let mut deleted_children = vec![0u32; count];
    let mut live_files = vec![0u32; count];
    // A live directory the walk did not list may hold anything.
    let mut incomplete: Vec<bool> = flags
        .iter()
        .map(|&row_flags| {
            EntryKind::from_bits(row_flags) == EntryKind::Dir
                && row_flags & (flag::DELETED | flag::WALKED) == 0
        })
        .collect();
    let mut root = DirStats::default();
    let mut root_incomplete = !root_walked;

    // What a directory row reports to whoever lists it.
    let reported = |row: usize, ordinal: usize, live_files: &[u32], incomplete: &[bool]| {
        if flags[row] & flag::DELETED != 0 {
            return (0, true);
        }
        match canonical.get(ordinal).map(|&target| target as usize) {
            Some(target) if target >= row => (live_files[target], !incomplete[target]),
            // The directory itself sits earlier in the tree and is not summed
            // yet: its contents are unknown from here.
            _ => (0, false),
        }
    };

    let mut ordinal = dir_rows.len();
    for row in (0..count).rev() {
        let row_flags = flags[row];
        let deleted = row_flags & flag::DELETED != 0;
        let (live, complete) = if EntryKind::from_bits(row_flags) == EntryKind::Dir {
            ordinal = ordinal.saturating_sub(1);
            reported(row, ordinal, &live_files, &incomplete)
        } else {
            (u32::from(!deleted), true)
        };
        match parent[row] {
            ROOT_PARENT => {
                root.children += 1;
                root.deleted_children += u32::from(deleted);
                root.live_files_below = root.live_files_below.saturating_add(live);
                root_incomplete |= !complete;
            }
            ORPHAN_PARENT => {}
            above => {
                let above = above as usize;
                children[above] += 1;
                deleted_children[above] += u32::from(deleted);
                live_files[above] = live_files[above].saturating_add(live);
                incomplete[above] |= !complete;
            }
        }
    }
    root.complete = !root_incomplete;

    let mut sections = Directories {
        children: Vec::with_capacity(dir_rows.len()),
        deleted_children: Vec::with_capacity(dir_rows.len()),
        live_files: Vec::with_capacity(dir_rows.len()),
        flags: Vec::with_capacity(dir_rows.len()),
        root,
    };
    for (ordinal, &row) in dir_rows.iter().enumerate() {
        let row = row as usize;
        // A repeated directory row shows the numbers of the row that holds
        // the children.
        let shown = canonical
            .get(ordinal)
            .map_or(row, |&target| target as usize);
        let walked = flags[row] & flag::WALKED != 0;
        let complete = walked && !incomplete[shown];
        sections.children.push(children[shown]);
        sections.deleted_children.push(deleted_children[shown]);
        sections.live_files.push(live_files[shown]);
        sections.flags.push(if complete { DIR_COMPLETE } else { 0 });
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_follow_the_catalog_rule() {
        assert_eq!(extension_of("Report.PDF"), Some("PDF"));
        assert_eq!(extension_of("archive.tar.gz"), Some("gz"));
        assert_eq!(extension_of("README"), None);
        assert_eq!(extension_of("trailing."), None);
        assert_eq!(extension_of(".gitignore"), None);
        assert_eq!(extension_of(".config.json"), Some("json"));
        assert_eq!(extension_of("证据.docx"), Some("docx"));
    }
}
