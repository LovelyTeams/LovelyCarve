//! Serializing a [`BuiltIndex`]: sections, section table, header.

use std::borrow::Cow;
use std::fs::OpenOptions;
use std::io::{BufWriter, Cursor, Seek, SeekFrom, Write};
use std::path::Path;

use rayon::prelude::*;
use zerocopy::IntoBytes;

use super::BuiltIndex;
use crate::error::IndexError;
use crate::format::{
    aligned, Header, SectionId, TableEntry, ALIGNMENT, HEADER_LEN, TABLE_ENTRY_LEN,
};
use crate::meta::Meta;
use crate::strings::{FileOffsets, StringColumn};

/// One section about to be written.
struct Section<'a> {
    id: u32,
    element: u32,
    bytes: Cow<'a, [u8]>,
}

impl BuiltIndex {
    /// Writes the index to a new file at `output` and flushes it to disk.
    /// Fails when the file already exists; a partly written file is left for
    /// the caller to remove. Returns the file's size in bytes.
    pub fn write_to(&self, output: &Path) -> Result<u64, IndexError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        let len = write_sections(&mut writer, self.row_count(), &self.sections())?;
        let file = writer
            .into_inner()
            .map_err(std::io::IntoInnerError::into_error)?;
        file.sync_all()?;
        Ok(len)
    }

    /// The bytes [`Self::write_to`] would put in the file.
    pub fn to_bytes(&self) -> Result<Vec<u8>, IndexError> {
        let sections = self.sections();
        // Room for every section with its padding, the header and the table.
        let capacity = sections
            .iter()
            .map(|section| section.bytes.len() + ALIGNMENT as usize + TABLE_ENTRY_LEN)
            .sum::<usize>()
            + HEADER_LEN;
        let mut cursor = Cursor::new(Vec::with_capacity(capacity));
        write_sections(&mut cursor, self.row_count(), &sections)?;
        Ok(cursor.into_inner())
    }

    fn sections<'a>(&'a self) -> Vec<Section<'a>> {
        let meta = Meta {
            identity: self.identity.clone(),
            summary: self.summary.clone(),
            root_end: self.root_end,
            time_rules: self.time_rules,
        };
        let mut sections: Vec<Section<'a>> = Vec::new();
        // An empty section is left out; readers take a missing one as empty.
        let mut put = |id: u32, element: u32, bytes: Cow<'a, [u8]>| {
            if !bytes.is_empty() {
                sections.push(Section { id, element, bytes });
            }
        };

        put(SectionId::Meta.code(), 1, Cow::Owned(meta.encode()));
        put(
            SectionId::Parent.code(),
            4,
            Cow::Borrowed(self.parent.as_bytes()),
        );
        put(
            SectionId::SubtreeEnd.code(),
            4,
            Cow::Borrowed(self.subtree_end.as_bytes()),
        );
        put(
            SectionId::Flags.code(),
            2,
            Cow::Borrowed(self.flags.as_bytes()),
        );
        put(
            SectionId::Size.code(),
            8,
            Cow::Borrowed(self.size.as_bytes()),
        );
        for (field, column) in self.times.iter().enumerate() {
            if let Some(column) = column {
                put(
                    SectionId::time_code(field),
                    8,
                    Cow::Borrowed(column.as_bytes()),
                );
            }
        }
        // A column of zeros is the reader's default for a missing section.
        if self.inode.iter().any(|&value| value != 0) {
            put(
                SectionId::Inode.code(),
                8,
                Cow::Borrowed(self.inode.as_bytes()),
            );
        }
        if self.meta_addr.iter().any(|&value| value != 0) {
            put(
                SectionId::MetaAddr.code(),
                8,
                Cow::Borrowed(self.meta_addr.as_bytes()),
            );
        }
        if self.meta_addr_high.iter().any(|&value| value != 0) {
            put(
                SectionId::MetaAddrHigh.code(),
                8,
                Cow::Borrowed(self.meta_addr_high.as_bytes()),
            );
        }
        put(
            SectionId::ExtId.code(),
            4,
            Cow::Borrowed(self.ext_id.as_bytes()),
        );
        put(
            SectionId::NameRank.code(),
            4,
            Cow::Borrowed(self.name_rank.as_bytes()),
        );
        put(
            SectionId::PathRank.code(),
            4,
            Cow::Borrowed(self.path_rank.as_bytes()),
        );
        put(
            SectionId::NidRank.code(),
            4,
            Cow::Borrowed(self.nid_rank.as_bytes()),
        );
        put(
            SectionId::ByName.code(),
            4,
            Cow::Borrowed(self.by_name.as_bytes()),
        );
        put(
            SectionId::ByMeta.code(),
            4,
            Cow::Borrowed(self.by_meta.as_bytes()),
        );
        put(
            SectionId::ByNid.code(),
            4,
            Cow::Borrowed(self.by_nid.as_bytes()),
        );
        put(
            SectionId::ByChild.code(),
            4,
            Cow::Borrowed(self.by_child.as_bytes()),
        );
        put(
            SectionId::ExtCounts.code(),
            4,
            Cow::Borrowed(self.extension_counts.as_bytes()),
        );
        put(
            SectionId::DirRows.code(),
            4,
            Cow::Borrowed(self.dir_rows.as_bytes()),
        );
        put(
            SectionId::DirChildren.code(),
            4,
            Cow::Borrowed(self.dir_children.as_bytes()),
        );
        put(
            SectionId::DirDeletedChildren.code(),
            4,
            Cow::Borrowed(self.dir_deleted_children.as_bytes()),
        );
        put(
            SectionId::DirLiveFiles.code(),
            4,
            Cow::Borrowed(self.dir_live_files.as_bytes()),
        );
        put(
            SectionId::DirFlags.code(),
            1,
            Cow::Borrowed(self.dir_flags.as_slice()),
        );
        put(
            SectionId::LinkRows.code(),
            4,
            Cow::Borrowed(self.link_rows.as_bytes()),
        );
        put(
            SectionId::ParentIdRows.code(),
            4,
            Cow::Borrowed(self.parent_id_rows.as_bytes()),
        );
        put(
            SectionId::PathRows.code(),
            4,
            Cow::Borrowed(self.path_rows.as_bytes()),
        );
        put(
            SectionId::PathKinds.code(),
            1,
            Cow::Borrowed(self.path_kinds.as_slice()),
        );
        put(
            SectionId::TimeKeys.code(),
            8,
            Cow::Borrowed(self.time_keys.as_bytes()),
        );
        put(
            SectionId::OrphanStarts.code(),
            4,
            Cow::Borrowed(self.orphan_starts.as_bytes()),
        );
        drop(put);

        for (offsets_id, bytes_id, column) in [
            (SectionId::NameOffsets, SectionId::NameBytes, &self.names),
            (
                SectionId::NameLowOffsets,
                SectionId::NameLowBytes,
                &self.names_low,
            ),
            (SectionId::NidOffsets, SectionId::NidBytes, &self.nids),
            (SectionId::ExtOffsets, SectionId::ExtBytes, &self.extensions),
            (SectionId::LinkOffsets, SectionId::LinkBytes, &self.links),
            (
                SectionId::ParentIdOffsets,
                SectionId::ParentIdBytes,
                &self.parent_ids,
            ),
            (SectionId::PathOffsets, SectionId::PathBytes, &self.paths),
            (
                SectionId::TimeOffsets,
                SectionId::TimeBytes,
                &self.time_texts,
            ),
            (
                SectionId::OrphanOffsets,
                SectionId::OrphanBytes,
                &self.orphan_ids,
            ),
            (
                SectionId::UnreadableOffsets,
                SectionId::UnreadableBytes,
                &self.unreadable,
            ),
        ] {
            push_strings(&mut sections, offsets_id, bytes_id, column);
        }
        sections
    }
}

/// Adds the two sections of a string column: its offsets in the narrowest
/// width that fits, then its bytes.
fn push_strings<'a>(
    sections: &mut Vec<Section<'a>>,
    offsets_id: SectionId,
    bytes_id: SectionId,
    column: &'a StringColumn,
) {
    if column.len() == 0 {
        return;
    }
    let (element, offsets) = match column.file_offsets() {
        FileOffsets::Narrow(offsets) => (4, offsets.as_bytes().to_vec()),
        FileOffsets::Wide(offsets) => (8, offsets.as_bytes().to_vec()),
    };
    sections.push(Section {
        id: offsets_id.code(),
        element,
        bytes: Cow::Owned(offsets),
    });
    if !column.bytes().is_empty() {
        sections.push(Section {
            id: bytes_id.code(),
            element: 1,
            bytes: Cow::Borrowed(column.bytes()),
        });
    }
}

/// Writes header, sections and section table; returns the total length.
///
/// Two sections with the same element size and the same bytes are stored
/// once: both table entries name the same range. That is how a column equal
/// to another one (NTFS birth and creation times, an inode column equal to
/// the metadata address) costs nothing.
fn write_sections<W: Write + Seek>(
    out: &mut W,
    rows: u64,
    sections: &[Section<'_>],
) -> Result<u64, IndexError> {
    // Checksumming is most of the work besides the copy, and every section
    // has its own checksum.
    let checksums: Vec<u32> = sections
        .par_iter()
        .map(|section| crc32fast::hash(&section.bytes))
        .collect();
    out.write_all(&[0u8; HEADER_LEN])?;
    let mut position = HEADER_LEN as u64;
    let mut table: Vec<TableEntry> = Vec::with_capacity(sections.len());
    for (index, (section, &crc)) in sections.iter().zip(&checksums).enumerate() {
        let len = section.bytes.len() as u64;
        let stored = sections
            .iter()
            .take(index)
            .zip(&table)
            .find(|(earlier, entry)| {
                earlier.element == section.element
                    && entry.crc == crc
                    && entry.len == len
                    && earlier.bytes == section.bytes
            })
            .map(|(_, entry)| entry.offset);
        let offset = if let Some(offset) = stored {
            offset
        } else {
            let start = pad_to_boundary(out, position)?;
            out.write_all(&section.bytes)?;
            position = start + len;
            start
        };
        table.push(TableEntry {
            id: section.id,
            element: section.element,
            offset,
            len,
            crc,
        });
    }
    let table_offset = pad_to_boundary(out, position)?;
    let table_bytes: Vec<u8> = table.iter().flat_map(TableEntry::encode).collect();
    out.write_all(&table_bytes)?;
    let file_len = table_offset + table_bytes.len() as u64;
    let header = Header {
        rows,
        section_count: table.len() as u32,
        table_offset,
        file_len,
        table_crc: crc32fast::hash(&table_bytes),
    };
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&header.encode())?;
    out.flush()?;
    Ok(file_len)
}

/// Writes zeros up to the next section boundary and returns it.
fn pad_to_boundary<W: Write>(out: &mut W, position: u64) -> Result<u64, IndexError> {
    let start = aligned(position);
    let padding = [0u8; 8];
    out.write_all(&padding[..(start - position) as usize])?;
    Ok(start)
}
