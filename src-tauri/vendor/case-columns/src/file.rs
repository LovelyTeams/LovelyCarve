//! The container every file of this crate uses.
//!
//! ```text
//! header (64 bytes)
//! sections, each starting on an 8-byte boundary
//! section table (32 bytes per section)
//! ```
//!
//! Everything is little-endian. A section is one column: a run of equally
//! sized elements (1, 2, 4 or 8 bytes), or raw bytes (element 1). Each
//! section carries a CRC-32 of its bytes, the table one of itself and the
//! header one of its first 60 bytes. Readers look sections up by id and
//! ignore ids they do not know, so adding a section needs no new format
//! version; changing what an existing one means does.
//!
//! Header: magic (8), format version (4), header length (4), rows (8),
//! section count (4), reserved (4), table offset (8), file length (8),
//! reserved (8), table CRC (4), header CRC (4).
//!
//! Table entry: id (4), element size (4), offset (8), length (8), CRC (4),
//! reserved (4).

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::error::ColumnError;

pub(crate) const HEADER_LEN: usize = 64;
const TABLE_ENTRY_LEN: usize = 32;
const ALIGNMENT: usize = 8;

/// What a file holds: its signature, format version and a name for
/// messages.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Kind {
    pub magic: [u8; 8],
    pub version: u32,
    pub name: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TableEntry {
    id: u32,
    element: u32,
    offset: u64,
    len: u64,
    crc: u32,
}

impl TableEntry {
    fn encode(&self) -> [u8; TABLE_ENTRY_LEN] {
        let mut bytes = [0u8; TABLE_ENTRY_LEN];
        bytes[0..4].copy_from_slice(&self.id.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.element.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.offset.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.len.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.crc.to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            id: read_u32(bytes, 0)?,
            element: read_u32(bytes, 4)?,
            offset: read_u64(bytes, 8)?,
            len: read_u64(bytes, 16)?,
            crc: read_u32(bytes, 24)?,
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

fn padding(len: usize) -> usize {
    len.next_multiple_of(ALIGNMENT) - len
}

/// One section about to be written: id, element size and bytes.
pub(crate) struct Section {
    pub id: u32,
    pub element: u32,
    pub bytes: Vec<u8>,
}

/// The sections of a file in the order they are written, and the layout
/// that follows from them.
struct Layout<'a> {
    sections: Vec<&'a Section>,
    entries: Vec<TableEntry>,
    table_offset: u64,
    file_len: u64,
}

fn layout(sections: &[Section]) -> Result<Layout<'_>, ColumnError> {
    // An empty section is left out; readers take a missing one as empty.
    let mut ordered: Vec<&Section> = sections
        .iter()
        .filter(|section| !section.bytes.is_empty())
        .collect();
    ordered.sort_by_key(|section| section.id);
    if ordered.windows(2).any(|pair| pair[0].id == pair[1].id) {
        return Err(ColumnError::corrupt("two sections share an id"));
    }
    let mut offset = HEADER_LEN as u64;
    let mut entries = Vec::with_capacity(ordered.len());
    for section in &ordered {
        entries.push(TableEntry {
            id: section.id,
            element: section.element,
            offset,
            len: section.bytes.len() as u64,
            crc: crc32fast::hash(&section.bytes),
        });
        offset += (section.bytes.len() + padding(section.bytes.len())) as u64;
    }
    let file_len = offset + (entries.len() * TABLE_ENTRY_LEN) as u64;
    Ok(Layout {
        sections: ordered,
        entries,
        table_offset: offset,
        file_len,
    })
}

fn header(kind: &Kind, rows: u64, layout: &Layout<'_>, table: &[u8]) -> [u8; HEADER_LEN] {
    let mut bytes = [0u8; HEADER_LEN];
    bytes[0..8].copy_from_slice(&kind.magic);
    bytes[8..12].copy_from_slice(&kind.version.to_le_bytes());
    bytes[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    bytes[16..24].copy_from_slice(&rows.to_le_bytes());
    bytes[24..28].copy_from_slice(&(layout.entries.len() as u32).to_le_bytes());
    bytes[32..40].copy_from_slice(&layout.table_offset.to_le_bytes());
    bytes[40..48].copy_from_slice(&layout.file_len.to_le_bytes());
    bytes[56..60].copy_from_slice(&crc32fast::hash(table).to_le_bytes());
    let crc = crc32fast::hash(&bytes[..60]);
    bytes[60..64].copy_from_slice(&crc.to_le_bytes());
    bytes
}

fn write_all(
    out: &mut impl Write,
    kind: &Kind,
    rows: u64,
    sections: &[Section],
) -> Result<u64, ColumnError> {
    let layout = layout(sections)?;
    let table: Vec<u8> = layout.entries.iter().flat_map(TableEntry::encode).collect();
    out.write_all(&header(kind, rows, &layout, &table))?;
    let zeros = [0u8; ALIGNMENT];
    for section in &layout.sections {
        out.write_all(&section.bytes)?;
        out.write_all(&zeros[..padding(section.bytes.len())])?;
    }
    out.write_all(&table)?;
    Ok(layout.file_len)
}

/// Writes `sections` as a file of `kind` with `rows` rows to the new file
/// `path` and flushes it to disk. Fails when the file exists; a partly
/// written file is left for the caller to remove. Returns the file size.
pub(crate) fn write_file(
    path: &Path,
    kind: &Kind,
    rows: u64,
    sections: &[Section],
) -> Result<u64, ColumnError> {
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    let len = write_all(&mut out, kind, rows, sections)?;
    let file = out
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)?;
    file.sync_all()?;
    Ok(len)
}

/// The bytes [`write_file`] would write.
pub(crate) fn to_bytes(
    kind: &Kind,
    rows: u64,
    sections: &[Section],
) -> Result<Vec<u8>, ColumnError> {
    let mut bytes = Vec::new();
    write_all(&mut bytes, kind, rows, sections)?;
    Ok(bytes)
}

/// One section of an opened file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found<'a> {
    pub element: u32,
    pub bytes: &'a [u8],
}

enum Backing {
    Mapped(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl Backing {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Mapped(map) => map,
            Self::Owned(bytes) => bytes,
        }
    }
}

/// Maps `file` read-only.
#[allow(unsafe_code)]
fn map_file(file: &File) -> std::io::Result<Backing> {
    // SAFETY: a mapping is only sound while nobody changes the file under it.
    // A column file is written once to a staging directory, flushed, moved
    // into place and never written again; a rebuild produces a new file under
    // a new name. The mapping is read-only, and every offset read from it is
    // bounds-checked before use, so a file damaged before it was mapped gives
    // errors, not undefined behaviour.
    let map = unsafe { memmap2::Mmap::map(file) }?;
    Ok(Backing::Mapped(map))
}

/// An opened file: its bytes, row count and section table. Opening checks
/// the header, the table and that every section lies inside the file; it
/// reads no section data.
pub(crate) struct ColumnFile {
    backing: Backing,
    rows: u64,
    /// Sorted by id.
    table: Vec<TableEntry>,
    /// For ids below [`DIRECT_IDS`]: the table index plus one, 0 when absent.
    direct: [u8; DIRECT_IDS],
}

/// Section ids looked up without a search: every id the kinds of this crate
/// use is below it.
const DIRECT_IDS: usize = 64;

impl ColumnFile {
    pub(crate) fn open(path: &Path, kind: &Kind) -> Result<Self, ColumnError> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let backing = if len == 0 {
            // An empty file cannot be mapped on every platform.
            Backing::Owned(Vec::new())
        } else {
            map_file(&file)?
        };
        Self::parse(backing, kind)
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>, kind: &Kind) -> Result<Self, ColumnError> {
        Self::parse(Backing::Owned(bytes), kind)
    }

    fn parse(backing: Backing, kind: &Kind) -> Result<Self, ColumnError> {
        let bytes = backing.bytes();
        let header = bytes.get(..HEADER_LEN).ok_or_else(|| {
            ColumnError::Unsupported(format!("{}: file is shorter than a header", kind.name))
        })?;
        if header.get(..8) != Some(&kind.magic[..]) {
            return Err(ColumnError::Unsupported(format!(
                "{}: missing signature",
                kind.name
            )));
        }
        let version = read_u32(header, 8).unwrap_or_default();
        if version != kind.version {
            return Err(ColumnError::Unsupported(format!(
                "{}: format version {version}, this build reads {}",
                kind.name, kind.version
            )));
        }
        let stored_crc = read_u32(header, 60).unwrap_or_default();
        if read_u32(header, 12) != Some(HEADER_LEN as u32)
            || crc32fast::hash(header.get(..60).unwrap_or_default()) != stored_crc
        {
            return Err(ColumnError::corrupt("header checksum mismatch"));
        }
        let short = || ColumnError::corrupt("short header");
        let rows = read_u64(header, 16).ok_or_else(short)?;
        let count = read_u32(header, 24).ok_or_else(short)? as usize;
        let table_offset = read_u64(header, 32).ok_or_else(short)?;
        let file_len = read_u64(header, 40).ok_or_else(short)?;
        let table_crc = read_u32(header, 56).ok_or_else(short)?;
        if file_len != bytes.len() as u64 {
            return Err(ColumnError::corrupt(format!(
                "header says {file_len} bytes, the file has {}",
                bytes.len()
            )));
        }
        let table_len = count
            .checked_mul(TABLE_ENTRY_LEN)
            .ok_or_else(|| ColumnError::corrupt("section table too large"))?;
        let table_start = usize::try_from(table_offset)
            .ok()
            .filter(|start| *start >= HEADER_LEN && start % ALIGNMENT == 0)
            .ok_or_else(|| ColumnError::corrupt("misplaced section table"))?;
        let table = table_start
            .checked_add(table_len)
            .and_then(|end| bytes.get(table_start..end))
            .filter(|table| table_start + table.len() == bytes.len())
            .ok_or_else(|| ColumnError::corrupt("section table outside the file"))?;
        if crc32fast::hash(table) != table_crc {
            return Err(ColumnError::corrupt("section table checksum mismatch"));
        }
        let mut entries = Vec::with_capacity(count);
        for raw in table.as_chunks::<TABLE_ENTRY_LEN>().0 {
            let entry =
                TableEntry::decode(raw).ok_or_else(|| ColumnError::corrupt("short table entry"))?;
            let fits = entry.offset >= HEADER_LEN as u64
                && entry.offset % ALIGNMENT as u64 == 0
                && entry
                    .offset
                    .checked_add(entry.len)
                    .is_some_and(|end| end <= table_offset);
            if !fits
                || !matches!(entry.element, 1 | 2 | 4 | 8)
                || entry.len % u64::from(entry.element) != 0
            {
                return Err(ColumnError::corrupt(format!(
                    "section {} does not fit the file",
                    entry.id
                )));
            }
            entries.push(entry);
        }
        if entries.windows(2).any(|pair| pair[0].id >= pair[1].id) {
            return Err(ColumnError::corrupt("section table is not ordered by id"));
        }
        let mut direct = [0u8; DIRECT_IDS];
        for (index, entry) in entries.iter().enumerate().take(usize::from(u8::MAX) - 1) {
            if let Some(slot) = direct.get_mut(entry.id as usize) {
                *slot = index as u8 + 1;
            }
        }
        Ok(Self {
            backing,
            rows,
            table: entries,
            direct,
        })
    }

    pub(crate) fn rows(&self) -> u64 {
        self.rows
    }

    /// Size of the file in bytes.
    pub(crate) fn len(&self) -> u64 {
        self.backing.bytes().len() as u64
    }

    /// The section with `id`, when the file has one.
    pub(crate) fn section(&self, id: u32) -> Option<Found<'_>> {
        let at = match self.direct.get(id as usize) {
            Some(0) => return None,
            Some(slot) => usize::from(*slot) - 1,
            None => self
                .table
                .binary_search_by_key(&id, |entry| entry.id)
                .ok()?,
        };
        let entry = self.table.get(at)?;
        let start = usize::try_from(entry.offset).ok()?;
        let end = start.checked_add(usize::try_from(entry.len).ok()?)?;
        Some(Found {
            element: entry.element,
            bytes: self.backing.bytes().get(start..end)?,
        })
    }

    /// Where each section lies, as (offset, length), for tests that damage
    /// files.
    #[cfg(test)]
    pub(crate) fn section_spans(&self) -> Vec<(usize, usize)> {
        self.table
            .iter()
            .map(|entry| (entry.offset as usize, entry.len as usize))
            .collect()
    }

    /// Checks the checksum of every section.
    pub(crate) fn verify_checksums(&self) -> Result<(), ColumnError> {
        for entry in &self.table {
            let bytes = self
                .section(entry.id)
                .ok_or_else(|| ColumnError::corrupt("section vanished"))?
                .bytes;
            if crc32fast::hash(bytes) != entry.crc {
                return Err(ColumnError::corrupt(format!(
                    "section {} checksum mismatch",
                    entry.id
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: Kind = Kind {
        magic: *b"LCTESTFL",
        version: 3,
        name: "test file",
    };

    fn sections() -> Vec<Section> {
        vec![
            Section {
                id: 7,
                element: 8,
                bytes: 42u64.to_le_bytes().to_vec(),
            },
            Section {
                id: 2,
                element: 1,
                bytes: b"hello".to_vec(),
            },
            Section {
                id: 9,
                element: 4,
                bytes: Vec::new(),
            },
        ]
    }

    #[test]
    fn sections_round_trip_through_a_file_and_memory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.bin");
        let written = write_file(&path, &KIND, 5, &sections()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len() as u64, written);
        assert_eq!(to_bytes(&KIND, 5, &sections()).unwrap(), bytes);
        for file in [
            ColumnFile::open(&path, &KIND).unwrap(),
            ColumnFile::from_bytes(bytes, &KIND).unwrap(),
        ] {
            assert_eq!(file.rows(), 5);
            assert_eq!(file.section(2).unwrap().bytes, b"hello");
            assert_eq!(file.section(7).unwrap().element, 8);
            // An empty section is not written.
            assert!(file.section(9).is_none());
            file.verify_checksums().unwrap();
        }
        // A file is never overwritten.
        assert!(write_file(&path, &KIND, 5, &sections()).is_err());
    }

    #[test]
    fn foreign_and_damaged_files_are_told_apart() {
        let bytes = to_bytes(&KIND, 5, &sections()).unwrap();
        let other = Kind {
            magic: *b"LCOTHER_",
            ..KIND
        };
        assert!(matches!(
            ColumnFile::from_bytes(bytes.clone(), &other),
            Err(ColumnError::Unsupported(_))
        ));
        let newer = Kind { version: 4, ..KIND };
        assert!(matches!(
            ColumnFile::from_bytes(bytes.clone(), &newer),
            Err(ColumnError::Unsupported(_))
        ));
        let mut header = bytes.clone();
        header[20] ^= 1;
        assert!(matches!(
            ColumnFile::from_bytes(header, &KIND),
            Err(ColumnError::Corrupt(_))
        ));
        let mut data = bytes.clone();
        data[HEADER_LEN] ^= 1;
        let file = ColumnFile::from_bytes(data, &KIND).unwrap();
        assert!(matches!(
            file.verify_checksums(),
            Err(ColumnError::Corrupt(_))
        ));
        let mut truncated = bytes;
        truncated.pop();
        assert!(ColumnFile::from_bytes(truncated, &KIND).is_err());
        assert!(ColumnFile::from_bytes(Vec::new(), &KIND).is_err());
    }
}
