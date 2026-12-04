//! The row model shared by the builder and the reader.

use std::borrow::Cow;

/// What one indexed row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EntryKind {
    Dir = 0,
    File = 1,
    Symlink = 2,
    Unallocated = 3,
}

impl EntryKind {
    /// The kind stored in a row's flags.
    pub(crate) fn from_bits(bits: u16) -> Self {
        match bits & crate::format::flag::KIND_MASK {
            0 => Self::Dir,
            1 => Self::File,
            2 => Self::Symlink,
            _ => Self::Unallocated,
        }
    }
}

/// The five timestamps of a row, in the order their columns are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TimeField {
    Modified = 0,
    Accessed = 1,
    /// Metadata change (the MFT record change time on NTFS).
    Changed = 2,
    Created = 3,
    Birth = 4,
}

impl TimeField {
    pub const ALL: [Self; 5] = [
        Self::Modified,
        Self::Accessed,
        Self::Changed,
        Self::Created,
        Self::Birth,
    ];

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// One row as a volume walk hands it to the builder. Every field comes back
/// byte for byte from [`crate::VolumeIndex::entry`].
#[derive(Clone, Copy, Debug)]
pub struct EntryFields<'a> {
    /// The node id minted by the volume adapter.
    pub id: &'a str,
    pub name: &'a str,
    /// The node's own parent reference. Usually the id of the directory the
    /// row is listed under; a named data stream points at its owning file.
    pub parent_id: Option<&'a str>,
    pub kind: EntryKind,
    pub size: u64,
    pub deleted: bool,
    pub inode: Option<u64>,
    /// Timestamp text indexed by [`TimeField`], exactly as the adapter wrote it.
    pub timestamps: [Option<&'a str>; 5],
    pub link_target: Option<&'a str>,
    pub has_snapshot: bool,
    /// Filesystem metadata address of the row (an MFT record, an inode).
    pub meta_addr: u64,
    /// Sub-structure word of the address (a stream hash, a subvolume id).
    pub meta_addr_high: u64,
}

/// One row read back from an index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub parent_id: Option<&'a str>,
    pub kind: EntryKind,
    pub size: u64,
    pub deleted: bool,
    pub inode: Option<u64>,
    /// Indexed by [`TimeField`]. Stored as numbers, so the text is rebuilt.
    pub timestamps: [Option<Cow<'a, str>>; 5],
    pub link_target: Option<&'a str>,
    pub has_snapshot: bool,
    pub meta_addr: u64,
    pub meta_addr_high: u64,
}

/// Which volume an index covers and which walk produced it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexIdentity {
    pub image_id: String,
    /// The query parent id of the volume's top-level rows.
    pub volume_key: String,
    pub vol_id: i64,
    /// When the walk that produced the rows started.
    pub built_at: String,
    pub fingerprint: String,
    pub indexed_at: String,
    pub source_volume_size: u64,
}

/// Child counts of one directory, or of the volume root.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirStats {
    /// Rows listed directly under the directory, deleted ones included.
    pub children: u32,
    pub deleted_children: u32,
    /// Live files, symlinks and unallocated rows anywhere below, reached
    /// through live directories only.
    pub live_files_below: u32,
    /// False when the walk did not list the directory or one of the live
    /// directories below it, so `live_files_below` may miss files.
    pub complete: bool,
}

/// A live directory the walk could not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable<'a> {
    /// The directory's node id, or the volume key for the top level. No row
    /// carries it when the directory's own record is what could not be read.
    pub id: &'a str,
    /// Its path within the volume; empty for the top level.
    pub path: &'a str,
    /// What the reader reported.
    pub error: &'a str,
}

/// What the builder knew about the walk as a whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexSummary {
    pub entry_count: u64,
    /// The walk stopped at its entry cap; counts are lower bounds.
    pub truncated: bool,
    /// The walk listed the top level of the volume in full.
    pub root_walked: bool,
    pub dir_count: u64,
    pub root: DirStats,
}
