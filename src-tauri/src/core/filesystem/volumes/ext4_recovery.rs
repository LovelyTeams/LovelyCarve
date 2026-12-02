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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirectoryRecord {
    pub inode: u64,
    pub name: String,
    pub file_type: u8,
}

/// The named records of one directory block, or `None` when the bytes are not
/// a directory block: every record length is at least 8, a multiple of 4 and
/// ends inside the block, the chain ends exactly at the end of the block, and
/// every record in use has a plausible name.
pub(crate) fn directory_records(block: &[u8]) -> Option<Vec<DirectoryRecord>> {
    let mut records = Vec::new();
    let mut offset = 0usize;
    while offset < block.len() {
        let header = block.get(offset..offset + 8)?;
        let inode = u64::from(u32::from_le_bytes([
            header[0], header[1], header[2], header[3],
        ]));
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
                name: String::from_utf8_lossy(name).into_owned(),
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

/// One journal version of an inode: the commit order and journal block of
/// the inode-table copy it was read from.
#[derive(Debug, Clone)]
pub(crate) struct InodeVersion {
    pub order: u32,
    pub journal_block: u32,
    pub inode: RawInode,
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
/// first; `live` is the inode as the volume holds it now.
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
    live: Option<&RawInode>,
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
        if live.is_some_and(|inode| is_linked(inode) && incarnation(inode) == identity) {
            continue;
        }
        let same: Vec<&InodeVersion> = versions
            .iter()
            .filter(|version| incarnation(&version.inode) == identity)
            .collect();
        let Some(chosen) = same
            .iter()
            .rev()
            .find(|version| has_content(&version.inode))
            .or(same.last())
        else {
            continue;
        };
        let at = named
            .iter()
            .map(|sighting| sighting.order)
            .filter(|order| *order <= chosen.order)
            .max()
            .or_else(|| named.iter().map(|sighting| sighting.order).min());
        let mut seen = HashSet::new();
        for sighting in named.iter().filter(|sighting| Some(sighting.order) == at) {
            if kind_matches(sighting.file_type, &chosen.inode) && seen.insert(&sighting.name) {
                deleted.push(DeletedFile {
                    name: sighting.name.clone(),
                    file_type: sighting.file_type,
                    version: (*chosen).clone(),
                });
            }
        }
    }
    deleted
}

/// The file the inode number held when a copy of commit `order` named it.
fn incarnation_at(versions: &[InodeVersion], order: u32) -> Option<Incarnation> {
    match versions.iter().rev().find(|version| version.order <= order) {
        Some(version) if is_linked(&version.inode) => Some(incarnation(&version.inode)),
        _ => versions
            .iter()
            .find(|version| version.order > order)
            .map(|version| incarnation(&version.inode)),
    }
}

/// The record's file type agrees with the version's mode; type 0 is a
/// directory without the FILETYPE feature. Devices, FIFOs and sockets are
/// not recovered.
fn kind_matches(file_type: u8, inode: &RawInode) -> bool {
    matches!(
        (file_type, inode.kind()),
        (1 | 0, NodeKind::File) | (2 | 0, NodeKind::Dir) | (7 | 0, NodeKind::Symlink)
    )
}

#[cfg(test)]
#[path = "ext4_recovery_tests.rs"]
mod tests;
