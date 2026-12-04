//! Deleted files of an ext directory rebuilt from journal copies.
//!
//! Since Linux 5.14 ext4 wipes a directory entry when it removes it, so the
//! slack of a live directory block no longer names deleted files. The jbd2
//! journal still holds earlier copies of the directory's blocks and of the
//! inode-table blocks. A name in such a copy points to an inode *number*;
//! which file that was is decided by the inode's generation and creation time,
//! which change every time the number is allocated again. All journal
//! versions of the inode that carry the same identity belong to one file.
//!
//! This module holds the decisions and no I/O: [`directory_records`] reads
//! one block copy, [`deleted_files`] picks, for one inode number, the files it
//! left in the directory and the version each is read from.

use std::collections::HashSet;

use crate::core::filesystem::tree::fs_tree::NodeKind;
use crate::core::filesystem::volumes::ext4_raw::{looks_like_filename, RawInode};

const EXTENT_MAGIC: u16 = 0xF30A;

/// One named record of a directory block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectoryRecord<'a> {
    pub inode: u32,
    pub name: &'a [u8],
    pub file_type: u8,
}

impl DirectoryRecord<'_> {
    /// The directory itself or its parent.
    pub(crate) fn is_dot(&self) -> bool {
        matches!(self.name, b"." | b"..")
    }
}

/// The named records of one directory block, or `None` when the bytes are not
/// a directory block: every record length is at least 8, a multiple of 4 and
/// ends inside the block, the chain ends exactly at the end of the block, and
/// every record in use has a plausible name.
pub(crate) fn directory_records(block: &[u8]) -> Option<Vec<DirectoryRecord<'_>>> {
    let mut records = Vec::new();
    let mut offset = 0usize;
    while offset < block.len() {
        let header = block.get(offset..offset + 8)?;
        let inode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let length = match u16::from_le_bytes([header[4], header[5]]) {
            // A 64 KiB block stores its single record length as 0 or 0xffff.
            0 | 0xffff if offset == 0 && block.len() == 65536 => 65536,
            length => usize::from(length),
        };
        let name_length = usize::from(header[6]);
        if length < 8
            || !length.is_multiple_of(4)
            || offset + length > block.len()
            || 8 + name_length > length
        {
            return None;
        }
        if inode != 0 {
            let name = &block[offset + 8..offset + 8 + name_length];
            if !looks_like_filename(name) {
                return None;
            }
            records.push(DirectoryRecord {
                inode,
                name,
                file_type: header[7],
            });
        }
        offset += length;
    }
    Some(records)
}

/// What tells two allocations of one inode number apart: `i_generation` and
/// the creation time, both set when the number is allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Incarnation {
    generation: u32,
    birth: Option<(u32, Option<u32>)>,
}

pub(crate) fn incarnation(inode: &RawInode) -> Incarnation {
    Incarnation {
        generation: inode.generation,
        birth: inode.crtime.map(|seconds| (seconds, inode.crtime_extra)),
    }
}

/// The inode is in use and linked from a directory. An inode on the orphan
/// list keeps a link count of 0 and reuses `i_dtime` as the list pointer.
pub(crate) fn is_linked(inode: &RawInode) -> bool {
    inode.links_count > 0 && inode.dtime == 0
}

/// The version still maps content: a size and an extent tree with entries,
/// a nonzero block pointer, inline data or a fast symlink target.
pub(crate) fn has_content(inode: &RawInode) -> bool {
    if inode.size == 0 {
        return false;
    }
    if inode.is_inline_data() {
        return true;
    }
    if inode.uses_extents() {
        return u16::from_le_bytes([inode.block[0], inode.block[1]]) == EXTENT_MAGIC
            && u16::from_le_bytes([inode.block[2], inode.block[3]]) > 0;
    }
    inode.block.iter().any(|byte| *byte != 0)
}

/// A name that pointed to the inode in a copy of the directory, with the
/// commit order of that copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sighting {
    pub order: u32,
    pub name: String,
    pub file_type: u8,
}

/// What an inode version decides about the files of its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InodeState {
    pub identity: Incarnation,
    pub linked: bool,
    pub content: bool,
    pub kind: NodeKind,
}

impl InodeState {
    pub(crate) fn of(inode: &RawInode) -> Self {
        Self {
            identity: incarnation(inode),
            linked: is_linked(inode),
            content: has_content(inode),
            kind: inode.kind(),
        }
    }
}

/// One journal version of an inode: the commit order and journal block of
/// the inode-table copy it was read from, and its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InodeVersion {
    pub order: u32,
    pub journal_block: u32,
    pub state: InodeState,
}

/// Adds the next `version` of an inode to its list, which starts at `first`
/// of `versions`. A run of versions in one state keeps only its first and its
/// last one: [`deleted_files`] decides by the state at a commit, by the state
/// that follows it and by the newest version of a state, so the ones between
/// them never change its answer.
pub(crate) fn push_version(versions: &mut Vec<InodeVersion>, first: usize, version: InodeVersion) {
    match &mut versions[first..] {
        [.., before, last] if before.state == version.state && last.state == version.state => {
            *last = version;
        }
        _ => versions.push(version),
    }
}

/// Whether [`deleted_files`] can find a deleted file among `versions` of an
/// inode, whatever names are known of it. Without a version no name tells
/// which file it belonged to, and a file that held the number in all of them
/// and is still linked is not deleted.
pub(crate) fn may_be_deleted(versions: &[InodeVersion], live: Option<InodeState>) -> bool {
    match live {
        Some(live) if live.linked => versions
            .iter()
            .any(|version| version.state.identity != live.identity),
        _ => !versions.is_empty(),
    }
}

/// A deleted file of the directory: its name and the version it reads.
#[derive(Debug, Clone)]
pub(crate) struct DeletedFile {
    pub name: String,
    pub file_type: u8,
    pub version: InodeVersion,
}

/// The deleted files one inode number left in a directory.
///
/// `sightings` are the names that pointed to the number in the directory's
/// journal copies and `versions` the number's journal versions, both oldest
/// first; `live` is the state of the inode as the volume holds it now.
///
/// Each sighting belongs to the file the number held at that commit: the
/// newest version logged at or before it when that one is linked, otherwise
/// the next version logged after it. A file still linked now is left out (an
/// old name of a renamed or moved file, or a removed hard link). Every other
/// file reads its newest version that still maps content — the state just
/// before truncation — or its newest version when none does, and is named as
/// the directory named it when that version was logged: rename chains (such
/// as the ones `shred -u` leaves) become one entry.
pub(crate) fn deleted_files(
    sightings: &[Sighting],
    versions: &[InodeVersion],
    live: Option<InodeState>,
) -> Vec<DeletedFile> {
    let mut files: Vec<(Incarnation, Vec<&Sighting>)> = Vec::new();
    for sighting in sightings {
        let Some(identity) = incarnation_at(versions, sighting.order) else {
            continue;
        };
        match files.iter_mut().find(|(key, _)| *key == identity) {
            Some((_, named)) => named.push(sighting),
            None => files.push((identity, vec![sighting])),
        }
    }

    let mut deleted = Vec::new();
    for (identity, named) in files {
        if live.is_some_and(|live| live.linked && live.identity == identity) {
            continue;
        }
        let mut same = versions
            .iter()
            .rev()
            .filter(|version| version.state.identity == identity);
        let Some(newest) = same.next() else {
            continue;
        };
        let chosen = std::iter::once(newest)
            .chain(same)
            .find(|version| version.state.content)
            .unwrap_or(newest);
        let at = named
            .iter()
            .map(|sighting| sighting.order)
            .filter(|order| *order <= chosen.order)
            .max()
            .or_else(|| named.iter().map(|sighting| sighting.order).min());
        let mut seen = HashSet::new();
        for sighting in named.iter().filter(|sighting| Some(sighting.order) == at) {
            if kind_matches(sighting.file_type, chosen.state.kind) && seen.insert(&sighting.name) {
                deleted.push(DeletedFile {
                    name: sighting.name.clone(),
                    file_type: sighting.file_type,
                    version: *chosen,
                });
            }
        }
    }
    deleted
}

/// The file the inode number held when a copy of commit `order` named it.
fn incarnation_at(versions: &[InodeVersion], order: u32) -> Option<Incarnation> {
    match versions.iter().rev().find(|version| version.order <= order) {
        Some(version) if version.state.linked => Some(version.state.identity),
        _ => versions
            .iter()
            .find(|version| version.order > order)
            .map(|version| version.state.identity),
    }
}

/// The record's file type agrees with the version's mode; type 0 is a
/// directory without the FILETYPE feature. Devices, FIFOs and sockets are
/// not recovered.
fn kind_matches(file_type: u8, kind: NodeKind) -> bool {
    matches!(
        (file_type, kind),
        (1 | 0, NodeKind::File) | (2 | 0, NodeKind::Dir) | (7 | 0, NodeKind::Symlink)
    )
}

#[cfg(test)]
#[path = "ext4_recovery_tests.rs"]
mod tests;
