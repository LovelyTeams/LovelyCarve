//! Constants and the fixed parts of the file: header and section table.
//!
//! ```text
//! header (64 bytes)
//! sections, each starting on an 8-byte boundary
//! section table (32 bytes per section)
//! ```
//!
//! Everything is little-endian. A section is one column: a run of equally
//! sized elements, or raw bytes. Readers look sections up by id and ignore ids
//! they do not know, so a new section needs no new format version; changing
//! what an existing section means does.

use crate::entry::TimeField;
use crate::error::IndexError;

pub(crate) const MAGIC: [u8; 8] = *b"LCVOLIDX";
/// Version of the format this crate reads and writes.
pub const FORMAT_VERSION: u32 = 2;
/// Extension of an index file, without the dot.
pub const FILE_EXTENSION: &str = "lcx";
pub(crate) const HEADER_LEN: usize = 64;
pub(crate) const TABLE_ENTRY_LEN: usize = 32;
pub(crate) const ALIGNMENT: u64 = 8;

/// `parent` of a top-level row of the volume.
pub(crate) const ROOT_PARENT: u32 = u32::MAX;
/// `parent` of a row whose query parent id names no directory of the index.
pub(crate) const ORPHAN_PARENT: u32 = u32::MAX - 1;
/// Most rows one index holds: row numbers stay below the two parent markers.
pub const MAX_ROWS: usize = (u32::MAX - 2) as usize;

/// A timestamp column's value for "no timestamp".
pub(crate) const TIME_NONE: i64 = i64::MIN;
/// A timestamp column's value for text kept only in the exception table.
pub(crate) const TIME_UNPARSED: i64 = i64::MIN + 1;

/// Bits of the per-row `flags` column.
pub(crate) mod flag {
    pub const KIND_MASK: u16 = 0b11;
    pub const DELETED: u16 = 1 << 2;
    /// A live directory the walk listed in full. One it could not read, or did
    /// not reach before its entry cap, lacks the bit.
    pub const WALKED: u16 = 1 << 3;
    pub const HAS_SNAPSHOT: u16 = 1 << 4;
    pub const HAS_INODE: u16 = 1 << 5;
    pub const PARENT_ID_MASK: u16 = 0b11 << 6;
    /// The node has no parent reference of its own.
    pub const PARENT_ID_NONE: u16 = 0;
    /// The node's parent reference is its query parent id.
    pub const PARENT_ID_SAME: u16 = 1 << 6;
    /// The node's parent reference is in the exception table.
    pub const PARENT_ID_OTHER: u16 = 2 << 6;
    pub const HAS_LINK: u16 = 1 << 8;
    pub const HAS_PATH_EXCEPTION: u16 = 1 << 9;
    pub const HAS_TIME_EXCEPTION: u16 = 1 << 10;
}

/// `path_kinds` value: the text replaces the last path component.
pub(crate) const PATH_TAIL: u8 = 0;
/// `path_kinds` value: the text is the row's whole path.
pub(crate) const PATH_ABSOLUTE: u8 = 1;

/// Bit of `dir_flags`: the walk listed the directory and every live one below.
pub(crate) const DIR_COMPLETE: u8 = 1;

/// The sections of format version 2. A string column is two sections: element
/// offsets (one more than it has strings; 4 or 8 bytes each) and the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub(crate) enum SectionId {
    Meta = 1,
    Parent = 2,
    SubtreeEnd = 3,
    Flags = 4,
    Size = 5,
    /// The five timestamp columns follow in `TimeField` order: 6 to 10.
    TimeFirst = 6,
    Inode = 11,
    MetaAddr = 12,
    MetaAddrHigh = 13,
    ExtId = 14,
    NameRank = 15,
    PathRank = 16,
    NidRank = 17,
    NameOffsets = 18,
    NameBytes = 19,
    NameLowOffsets = 20,
    NameLowBytes = 21,
    NidOffsets = 22,
    NidBytes = 23,
    ByName = 24,
    ByMeta = 25,
    /// Rows by node id: what finds a row by its id.
    ByNid = 26,
    /// Rows by (parent, lowercase name, row): what finds a child by name.
    ByChild = 27,
    ExtOffsets = 28,
    ExtBytes = 29,
    ExtCounts = 30,
    DirRows = 31,
    DirChildren = 32,
    DirDeletedChildren = 33,
    DirLiveFiles = 34,
    DirFlags = 35,
    LinkRows = 36,
    LinkOffsets = 37,
    LinkBytes = 38,
    ParentIdRows = 39,
    ParentIdOffsets = 40,
    ParentIdBytes = 41,
    PathRows = 42,
    PathKinds = 43,
    PathOffsets = 44,
    PathBytes = 45,
    TimeKeys = 46,
    TimeOffsets = 47,
    TimeBytes = 48,
    OrphanStarts = 49,
    OrphanOffsets = 50,
    OrphanBytes = 51,
    /// The directories the walk could not read, three strings each: node id,
    /// path within the volume and what the reader reported.
    UnreadableOffsets = 52,
    UnreadableBytes = 53,
}

impl SectionId {
    /// Every section but the timestamp columns, which share one id range.
    pub(crate) const ALL: [Self; 48] = [
        Self::Meta,
        Self::Parent,
        Self::SubtreeEnd,
        Self::Flags,
        Self::Size,
        Self::Inode,
        Self::MetaAddr,
        Self::MetaAddrHigh,
        Self::ExtId,
        Self::NameRank,
        Self::PathRank,
        Self::NidRank,
        Self::NameOffsets,
        Self::NameBytes,
        Self::NameLowOffsets,
        Self::NameLowBytes,
        Self::NidOffsets,
        Self::NidBytes,
        Self::ByName,
        Self::ByMeta,
        Self::ByNid,
        Self::ByChild,
        Self::ExtOffsets,
        Self::ExtBytes,
        Self::ExtCounts,
        Self::DirRows,
        Self::DirChildren,
        Self::DirDeletedChildren,
        Self::DirLiveFiles,
        Self::DirFlags,
        Self::LinkRows,
        Self::LinkOffsets,
        Self::LinkBytes,
        Self::ParentIdRows,
        Self::ParentIdOffsets,
        Self::ParentIdBytes,
        Self::PathRows,
        Self::PathKinds,
        Self::PathOffsets,
        Self::PathBytes,
        Self::TimeKeys,
        Self::TimeOffsets,
        Self::TimeBytes,
        Self::OrphanStarts,
        Self::OrphanOffsets,
        Self::OrphanBytes,
        Self::UnreadableOffsets,
        Self::UnreadableBytes,
    ];

    pub(crate) fn code(self) -> u32 {
        self as u32
    }

    /// The id of one timestamp column (`field` is a `TimeField` index).
    pub(crate) fn time_code(field: usize) -> u32 {
        Self::TimeFirst as u32 + field as u32
    }

    /// What the section with this id holds, for listings: `"NameBytes"`,
    /// `"TimeModified"`. `None` for an id this build does not know.
    pub(crate) fn name_of(id: u32) -> Option<String> {
        let time_field = id
            .checked_sub(Self::TimeFirst.code())
            .and_then(|field| TimeField::ALL.get(field as usize));
        if let Some(field) = time_field {
            return Some(format!("Time{field:?}"));
        }
        Self::ALL
            .iter()
            .find(|section| section.code() == id)
            .map(|section| format!("{section:?}"))
    }
}

/// One row of the section table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableEntry {
    pub id: u32,
    /// Bytes per element; 1 for raw bytes.
    pub element: u32,
    pub offset: u64,
    pub len: u64,
    pub crc: u32,
}

impl TableEntry {
    pub(crate) fn encode(&self) -> [u8; TABLE_ENTRY_LEN] {
        let mut bytes = [0u8; TABLE_ENTRY_LEN];
        bytes[0..4].copy_from_slice(&self.id.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.element.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.offset.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.len.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.crc.to_le_bytes());
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            id: read_u32(bytes, 0)?,
            element: read_u32(bytes, 4)?,
            offset: read_u64(bytes, 8)?,
            len: read_u64(bytes, 16)?,
            crc: read_u32(bytes, 24)?,
        })
    }
}

/// The fixed header at offset 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub rows: u64,
    pub section_count: u32,
    pub table_offset: u64,
    pub file_len: u64,
    pub table_crc: u32,
}

impl Header {
    pub(crate) fn encode(&self) -> [u8; HEADER_LEN] {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[0..8].copy_from_slice(&MAGIC);
        bytes[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        bytes[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        bytes[16..24].copy_from_slice(&self.rows.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.section_count.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.table_offset.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.file_len.to_le_bytes());
        bytes[56..60].copy_from_slice(&self.table_crc.to_le_bytes());
        let crc = crc32fast::hash(&bytes[..60]);
        bytes[60..64].copy_from_slice(&crc.to_le_bytes());
        bytes
    }

    /// Checks magic, version and the header's own checksum.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, IndexError> {
        let header = bytes.get(..HEADER_LEN).ok_or_else(|| {
            IndexError::Unsupported("file is shorter than an index header".into())
        })?;
        if header.get(..8) != Some(&MAGIC[..]) {
            return Err(IndexError::Unsupported("missing index signature".into()));
        }
        let version = read_u32(header, 8).unwrap_or_default();
        if version != FORMAT_VERSION {
            return Err(IndexError::Unsupported(format!(
                "format version {version}, this build reads {FORMAT_VERSION}"
            )));
        }
        let stored_crc = read_u32(header, 60).unwrap_or_default();
        if read_u32(header, 12) != Some(HEADER_LEN as u32)
            || crc32fast::hash(header.get(..60).unwrap_or_default()) != stored_crc
        {
            return Err(IndexError::corrupt("header checksum mismatch"));
        }
        let field = |value: Option<u64>| value.ok_or_else(|| IndexError::corrupt("short header"));
        Ok(Self {
            rows: field(read_u64(header, 16))?,
            section_count: read_u32(header, 24).unwrap_or_default(),
            table_offset: field(read_u64(header, 32))?,
            file_len: field(read_u64(header, 40))?,
            table_crc: read_u32(header, 56).unwrap_or_default(),
        })
    }
}

pub(crate) fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let raw = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(raw.try_into().ok()?))
}

pub(crate) fn read_u64(bytes: &[u8], at: usize) -> Option<u64> {
    let raw = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(raw.try_into().ok()?))
}

/// `offset` rounded up to the next section boundary.
pub(crate) fn aligned(offset: u64) -> u64 {
    offset.next_multiple_of(ALIGNMENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_table_entries_round_trip() {
        let header = Header {
            rows: 1_301_396,
            section_count: 40,
            table_offset: 123_456_784,
            file_len: 123_458_064,
            table_crc: 0xDEAD_BEEF,
        };
        let bytes = header.encode();
        assert_eq!(Header::decode(&bytes).expect("decode"), header);
        let entry = TableEntry {
            id: SectionId::NameBytes.code(),
            element: 1,
            offset: 4_096,
            len: 77,
            crc: 9,
        };
        assert_eq!(TableEntry::decode(&entry.encode()), Some(entry));
        assert_eq!(SectionId::time_code(4), 10);
        assert_eq!(SectionId::name_of(10).as_deref(), Some("TimeBirth"));
        assert_eq!(SectionId::name_of(19).as_deref(), Some("NameBytes"));
        assert_eq!(SectionId::name_of(0), None);
        assert_eq!(SectionId::name_of(54), None);
        assert_eq!(aligned(13), 16);
        assert_eq!(aligned(16), 16);
    }

    #[test]
    fn foreign_and_damaged_headers_are_told_apart() {
        let mut bytes = Header {
            rows: 1,
            section_count: 1,
            table_offset: 64,
            file_len: 96,
            table_crc: 0,
        }
        .encode();
        assert!(matches!(
            Header::decode(&bytes[..10]),
            Err(IndexError::Unsupported(_))
        ));
        bytes[20] ^= 1;
        assert!(matches!(
            Header::decode(&bytes),
            Err(IndexError::Corrupt(_))
        ));
        bytes[20] ^= 1;
        bytes[8] = 1;
        assert!(matches!(
            Header::decode(&bytes),
            Err(IndexError::Unsupported(_))
        ));
        bytes[0] = b'S';
        assert!(matches!(
            Header::decode(&bytes),
            Err(IndexError::Unsupported(_))
        ));
    }
}
