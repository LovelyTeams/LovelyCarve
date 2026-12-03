//! Collecting hits and laying them out as a chunk.

use std::collections::HashMap;
use std::path::Path;

use super::{section, Chunk, HitFields, EMPTY_PREVIEWS, KIND, MAX_ROWS};
use crate::columns::{uint_section, SparseBuilder, StrDictionary, StringsBuilder};
use crate::error::ColumnError;
use crate::file::{self, Section};
use crate::packed::{pack, BLOCK_BYTES};

/// Collects hits in sequence order.
#[derive(Default)]
pub struct ChunkBuilder {
    meta: Vec<u8>,
    seqs: Vec<u64>,
    source_ids: HashMap<Box<[u8]>, u32>,
    /// Per source, in id order: node id, volume, path, name, kind, MD5,
    /// SHA-256.
    source_strings: [StringsBuilder; 7],
    source_sizes: Vec<u64>,
    source_of: Vec<u32>,
    key: Vec<u8>,
    offsets: Vec<u64>,
    match_lens: Vec<u64>,
    match_counts: Vec<u64>,
    encodings: StrDictionary,
    encoding_of: Vec<u32>,
    /// (pattern, kind), each text with its length → id.
    pattern_ids: HashMap<Box<[u8]>, u32>,
    pattern_texts: StringsBuilder,
    pattern_kinds: StringsBuilder,
    pattern_of: Vec<u32>,
    contexts: StringsBuilder,
    previews: SparseBuilder,
    explicit_previews: Vec<u32>,
}

impl ChunkBuilder {
    pub fn new(meta: Vec<u8>) -> Self {
        Self {
            meta,
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.seqs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seqs.is_empty()
    }

    /// The sequence number of the last hit pushed.
    pub fn last_seq(&self) -> Option<u64> {
        self.seqs.last().copied()
    }

    fn source_id(&mut self, hit: &HitFields<'_>) -> Result<u32, ColumnError> {
        let texts = [
            hit.node_id,
            hit.volume_key,
            hit.file_path,
            hit.file_name,
            hit.source_kind,
            hit.md5,
            hit.sha256,
        ];
        self.key.clear();
        self.key.extend_from_slice(&hit.file_size.to_le_bytes());
        for text in texts {
            self.key
                .extend_from_slice(&(text.len() as u64).to_le_bytes());
            self.key.extend_from_slice(text.as_bytes());
        }
        if let Some(&id) = self.source_ids.get(self.key.as_slice()) {
            return Ok(id);
        }
        let id = u32::try_from(self.source_sizes.len())
            .map_err(|_| ColumnError::TooLarge("more than 2^32 sources"))?;
        self.source_ids.insert(self.key.as_slice().into(), id);
        for (column, text) in self.source_strings.iter_mut().zip(texts) {
            column.push(text.as_bytes());
        }
        self.source_sizes.push(hit.file_size);
        Ok(id)
    }

    fn pattern_id(&mut self, hit: &HitFields<'_>) -> Result<u32, ColumnError> {
        self.key.clear();
        for text in [hit.pattern, hit.pattern_kind] {
            self.key
                .extend_from_slice(&(text.len() as u64).to_le_bytes());
            self.key.extend_from_slice(text.as_bytes());
        }
        if let Some(&id) = self.pattern_ids.get(self.key.as_slice()) {
            return Ok(id);
        }
        let id = u32::try_from(self.pattern_ids.len())
            .map_err(|_| ColumnError::TooLarge("more than 2^32 patterns"))?;
        self.pattern_texts.push(hit.pattern.as_bytes());
        self.pattern_kinds.push(hit.pattern_kind.as_bytes());
        self.pattern_ids.insert(self.key.as_slice().into(), id);
        Ok(id)
    }

    /// Adds one hit. Sequence numbers must ascend strictly.
    pub fn push(&mut self, hit: &HitFields<'_>) -> Result<(), ColumnError> {
        if self.seqs.len() >= MAX_ROWS {
            return Err(ColumnError::TooLarge("more hits than one chunk holds"));
        }
        if self.seqs.last().is_some_and(|&last| last >= hit.seq) {
            return Err(ColumnError::corrupt(format!(
                "hit {} arrives after hit {}",
                hit.seq,
                self.seqs.last().copied().unwrap_or_default()
            )));
        }
        let row = self.seqs.len() as u32;
        let source = self.source_id(hit)?;
        let pattern = self.pattern_id(hit)?;
        let encoding = self.encodings.id_of(hit.encoding)?;
        self.seqs.push(hit.seq);
        self.source_of.push(source);
        self.offsets.push(hit.file_offset);
        self.match_lens.push(hit.match_len);
        self.match_counts.push(hit.match_count);
        self.encoding_of.push(encoding);
        self.pattern_of.push(pattern);
        self.contexts.push(hit.context.as_bytes());
        if let Some(preview) = hit.preview {
            // An explicit empty preview is kept apart from "derive it".
            if preview.is_empty() {
                self.explicit_previews.push(row);
            }
            self.previews.push(row, preview);
        }
        Ok(())
    }

    /// Lays the hits out as a chunk.
    pub fn finish(self) -> Result<BuiltChunk, ColumnError> {
        let rows = self.seqs.len();
        let identity: Vec<u32> = (0..rows as u32).collect();
        let mut sections = vec![
            Section {
                id: section::META,
                element: 1,
                bytes: self.meta,
            },
            uint_section(section::SEQ, self.seqs.iter().copied()),
            uint_section(
                section::SOURCE,
                self.source_of.iter().map(|&id| u64::from(id)),
            ),
            uint_section(section::SOURCE_SIZE, self.source_sizes.iter().copied()),
            uint_section(section::OFFSET, self.offsets.iter().copied()),
            uint_section(section::MATCH_LEN, self.match_lens.iter().copied()),
            uint_section(section::MATCH_COUNT, self.match_counts.iter().copied()),
            uint_section(
                section::ENCODING,
                self.encoding_of.iter().map(|&id| u64::from(id)),
            ),
            uint_section(
                section::PATTERN,
                self.pattern_of.iter().map(|&id| u64::from(id)),
            ),
            uint_section(
                EMPTY_PREVIEWS,
                self.explicit_previews.iter().map(|&row| u64::from(row)),
            ),
        ];
        for (column, (offsets, bytes)) in
            self.source_strings.into_iter().zip(section::SOURCE_STRINGS)
        {
            sections.extend(column.into_sections(offsets, bytes));
        }
        sections.extend(
            self.encodings
                .into_sections(section::ENCODING_TEXT.0, section::ENCODING_TEXT.1),
        );
        sections.extend(
            self.pattern_texts
                .into_sections(section::PATTERN_TEXT.0, section::PATTERN_TEXT.1),
        );
        sections.extend(
            self.pattern_kinds
                .into_sections(section::PATTERN_KIND.0, section::PATTERN_KIND.1),
        );
        let contexts = &self.contexts;
        sections.extend(pack(
            rows,
            BLOCK_BYTES,
            |row| contexts.get(row),
            section::CONTEXT,
        )?);
        sections.extend(self.previews.into_sections(section::PREVIEW, &identity));
        Ok(BuiltChunk {
            rows: rows as u64,
            sections,
        })
    }
}

/// A laid-out chunk, not yet written anywhere.
pub struct BuiltChunk {
    rows: u64,
    sections: Vec<Section>,
}

impl BuiltChunk {
    pub fn row_count(&self) -> u64 {
        self.rows
    }

    /// Writes the chunk to the new file `path` and flushes it to disk. Fails
    /// when the file exists.
    pub fn write_to(&self, path: &Path) -> Result<u64, ColumnError> {
        file::write_file(path, &KIND, self.rows, &self.sections)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, ColumnError> {
        file::to_bytes(&KIND, self.rows, &self.sections)
    }

    pub fn into_chunk(self) -> Result<Chunk, ColumnError> {
        Chunk::from_bytes(self.to_bytes()?)
    }
}
