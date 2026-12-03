//! Reading a chunk: opening it, its rows and its full check.

use std::ops::Range;
use std::path::Path;

use super::{section, Hit, HitFields, Source, SourceText, EMPTY_PREVIEWS, KIND, MAX_ROWS};
use crate::columns::{Sparse, Strings, Uints};
use crate::error::ColumnError;
use crate::file::ColumnFile;
use crate::packed::{scan_rows, Packed, PackedReader};

/// An opened chunk.
pub struct Chunk {
    file: ColumnFile,
    rows: u32,
}

/// The columns of a chunk, borrowed from its bytes. Building one locates
/// every section; a loop over the rows builds it once and reads from it.
#[derive(Clone, Copy)]
pub struct HitView<'a> {
    rows: u32,
    seq: Uints<'a>,
    source: Uints<'a>,
    source_strings: [Strings<'a>; 7],
    source_size: Uints<'a>,
    offset: Uints<'a>,
    match_len: Uints<'a>,
    match_count: Uints<'a>,
    encoding: Uints<'a>,
    encodings: Strings<'a>,
    pattern: Uints<'a>,
    pattern_texts: Strings<'a>,
    pattern_kinds: Strings<'a>,
    context: Packed<'a>,
    preview: Sparse<'a>,
    empty_previews: Uints<'a>,
}

fn missing(row: u32) -> ColumnError {
    ColumnError::corrupt(format!("hit row {row} out of range"))
}

impl<'a> HitView<'a> {
    pub fn row_count(&self) -> u32 {
        self.rows
    }

    /// The sequence number of `row`.
    pub fn seq(&self, row: u32) -> Result<u64, ColumnError> {
        self.seq.get(row as usize).ok_or_else(|| missing(row))
    }

    /// The first row whose sequence number is above `seq`.
    pub fn first_after(&self, seq: u64) -> u32 {
        match seq.checked_add(1) {
            Some(next) => self.seq.lower_bound(next) as u32,
            None => self.rows,
        }
    }

    /// The source id of `row`.
    pub fn source_of(&self, row: u32) -> Result<u32, ColumnError> {
        self.source
            .get_u32(row as usize)
            .ok_or_else(|| missing(row))
    }

    /// How many sources the chunk has.
    pub fn source_count(&self) -> u32 {
        self.source_size.len() as u32
    }

    /// One text field of source `source`.
    pub fn source_text(&self, source: u32, field: SourceText) -> Result<&'a str, ColumnError> {
        self.source_strings[field as usize].get(source as usize, "hit source")
    }

    /// The file size of source `source`.
    pub fn source_size(&self, source: u32) -> Result<u64, ColumnError> {
        self.source_size
            .get(source as usize)
            .ok_or_else(|| ColumnError::corrupt(format!("hit source {source} out of range")))
    }

    /// The pattern id of `row`.
    pub fn pattern_of(&self, row: u32) -> Result<u32, ColumnError> {
        self.pattern
            .get_u32(row as usize)
            .ok_or_else(|| missing(row))
    }

    /// How many (pattern, kind) entries the chunk has.
    pub fn pattern_count(&self) -> u32 {
        self.pattern_texts.len() as u32
    }

    /// The pattern and pattern kind of pattern id `pattern`.
    pub fn pattern(&self, pattern: u32) -> Result<(&'a str, &'a str), ColumnError> {
        Ok((
            self.pattern_texts.get(pattern as usize, "pattern")?,
            self.pattern_kinds.get(pattern as usize, "pattern kind")?,
        ))
    }

    /// A reader of the hits with their context. It keeps the block of
    /// contexts it decoded last, so reading rows in order decodes each block
    /// once.
    pub fn reader(&self) -> HitReader<'a> {
        HitReader {
            view: *self,
            contexts: self.context.reader(),
        }
    }

    /// Scans `rows` in ranges, on several threads when there are many, each
    /// with its own reader, and returns the results in row order.
    pub fn scan<T: Send, E: Send>(
        &self,
        rows: Range<u32>,
        scan: impl Fn(&mut HitReader<'a>, Range<u32>) -> Result<T, E> + Sync + Send,
    ) -> Result<Vec<T>, E> {
        scan_rows(
            rows.start as usize..rows.end as usize,
            || self.reader(),
            |reader, rows| scan(reader, rows.start as u32..rows.end as u32),
        )
    }

    /// The preview stored for `row`; `None` when it is to be derived from
    /// the context.
    pub fn preview(&self, row: u32) -> Result<Option<&'a str>, ColumnError> {
        let stored = self.preview.get(row, "hit preview")?;
        if !stored.is_empty() {
            return Ok(Some(stored));
        }
        Ok(self
            .empty_previews
            .contains_sorted(u64::from(row))
            .then_some(""))
    }
}

/// Reads hits with their contexts.
pub struct HitReader<'a> {
    view: HitView<'a>,
    contexts: PackedReader<'a>,
}

impl HitReader<'_> {
    /// The context of `row`.
    pub fn context(&mut self, row: u32) -> Result<&str, ColumnError> {
        self.contexts.text(row as usize, "hit context")
    }

    /// The fields of `row` as they were pushed: what [`ChunkBuilder::push`]
    /// takes, for copying hits into another chunk.
    ///
    /// [`ChunkBuilder::push`]: super::ChunkBuilder::push
    pub fn fields(&mut self, row: u32) -> Result<HitFields<'_>, ColumnError> {
        let view = self.view;
        let index = row as usize;
        let number = |column: &Uints<'_>| column.get(index).ok_or_else(|| missing(row));
        let id = |column: &Uints<'_>| -> Result<usize, ColumnError> {
            usize::try_from(number(column)?).map_err(|_| missing(row))
        };
        let source = id(&view.source)?;
        let pattern = id(&view.pattern)?;
        let text =
            |field: SourceText| view.source_strings[field as usize].get(source, "hit source");
        Ok(HitFields {
            seq: number(&view.seq)?,
            node_id: text(SourceText::NodeId)?,
            volume_key: text(SourceText::VolumeKey)?,
            file_path: text(SourceText::FilePath)?,
            file_name: text(SourceText::FileName)?,
            file_size: view.source_size.get(source).ok_or_else(|| missing(row))?,
            source_kind: text(SourceText::SourceKind)?,
            md5: text(SourceText::Md5)?,
            sha256: text(SourceText::Sha256)?,
            file_offset: number(&view.offset)?,
            match_len: number(&view.match_len)?,
            match_count: number(&view.match_count)?,
            encoding: view.encodings.get(id(&view.encoding)?, "encoding")?,
            pattern: view.pattern_texts.get(pattern, "pattern")?,
            pattern_kind: view.pattern_kinds.get(pattern, "pattern kind")?,
            context: self.contexts.text(index, "hit context")?,
            preview: view.preview(row)?,
        })
    }
}

impl Chunk {
    pub fn open(path: &Path) -> Result<Self, ColumnError> {
        Self::checked(ColumnFile::open(path, &KIND)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, ColumnError> {
        Self::checked(ColumnFile::from_bytes(bytes, &KIND)?)
    }

    fn checked(file: ColumnFile) -> Result<Self, ColumnError> {
        let rows = usize::try_from(file.rows())
            .ok()
            .filter(|rows| *rows <= MAX_ROWS)
            .ok_or_else(|| ColumnError::corrupt("more rows than a chunk holds"))?;
        let chunk = Self {
            file,
            rows: rows as u32,
        };
        let view = chunk.view();
        let per_row = [
            view.seq.len(),
            view.source.len(),
            view.offset.len(),
            view.match_len.len(),
            view.match_count.len(),
            view.encoding.len(),
            view.pattern.len(),
        ];
        if per_row.iter().any(|len| *len != rows) {
            return Err(ColumnError::corrupt("a hit column does not cover the rows"));
        }
        let sources = view.source_size.len();
        if view
            .source_strings
            .iter()
            .any(|column| column.len() != sources)
            || view.pattern_texts.len() != view.pattern_kinds.len()
        {
            return Err(ColumnError::corrupt(
                "the source or pattern columns disagree",
            ));
        }
        Ok(chunk)
    }

    /// The columns of the chunk, for reading many rows.
    pub fn view(&self) -> HitView<'_> {
        let file = &self.file;
        HitView {
            rows: self.rows,
            seq: Uints::of(file.section(section::SEQ)),
            source: Uints::of(file.section(section::SOURCE)),
            source_strings: section::SOURCE_STRINGS
                .map(|(offsets, bytes)| Strings::of(file, offsets, bytes)),
            source_size: Uints::of(file.section(section::SOURCE_SIZE)),
            offset: Uints::of(file.section(section::OFFSET)),
            match_len: Uints::of(file.section(section::MATCH_LEN)),
            match_count: Uints::of(file.section(section::MATCH_COUNT)),
            encoding: Uints::of(file.section(section::ENCODING)),
            encodings: Strings::of(file, section::ENCODING_TEXT.0, section::ENCODING_TEXT.1),
            pattern: Uints::of(file.section(section::PATTERN)),
            pattern_texts: Strings::of(file, section::PATTERN_TEXT.0, section::PATTERN_TEXT.1),
            pattern_kinds: Strings::of(file, section::PATTERN_KIND.0, section::PATTERN_KIND.1),
            context: Packed::of(file, section::CONTEXT),
            preview: Sparse::of(file, section::PREVIEW),
            empty_previews: Uints::of(file.section(EMPTY_PREVIEWS)),
        }
    }

    pub fn row_count(&self) -> u32 {
        self.rows
    }

    pub fn file_len(&self) -> u64 {
        self.file.len()
    }

    pub fn meta(&self) -> &[u8] {
        self.file
            .section(section::META)
            .map_or(&[][..], |found| found.bytes)
    }

    /// The sequence number of `row`.
    pub fn seq(&self, row: u32) -> Result<u64, ColumnError> {
        self.view().seq(row)
    }

    /// The first row whose sequence number is above `seq`.
    pub fn first_after(&self, seq: u64) -> u32 {
        self.view().first_after(seq)
    }

    /// The source id of `row`.
    pub fn source_of(&self, row: u32) -> Result<u32, ColumnError> {
        self.view().source_of(row)
    }

    /// How many sources the chunk has.
    pub fn source_count(&self) -> u32 {
        self.view().source_count()
    }

    /// One text field of source `source`.
    pub fn source_text(&self, source: u32, field: SourceText) -> Result<&str, ColumnError> {
        self.view().source_text(source, field)
    }

    /// The file size of source `source`.
    pub fn source_size(&self, source: u32) -> Result<u64, ColumnError> {
        self.view().source_size(source)
    }

    /// How many (pattern, kind) entries the chunk has.
    pub fn pattern_count(&self) -> u32 {
        self.view().pattern_count()
    }

    /// The pattern and pattern kind of pattern id `pattern`.
    pub fn pattern(&self, pattern: u32) -> Result<(&str, &str), ColumnError> {
        self.view().pattern(pattern)
    }

    /// The pattern id of `row`.
    pub fn pattern_of(&self, row: u32) -> Result<u32, ColumnError> {
        self.view().pattern_of(row)
    }

    /// The preview stored for `row`; `None` when it is to be derived from
    /// the context.
    pub fn preview(&self, row: u32) -> Result<Option<&str>, ColumnError> {
        self.view().preview(row)
    }

    /// Every source, by id.
    pub fn sources(&self) -> Result<Vec<Source>, ColumnError> {
        let view = self.view();
        (0..view.source_count())
            .map(|id| {
                let text = |field| view.source_text(id, field).map(str::to_owned);
                Ok(Source {
                    node_id: text(SourceText::NodeId)?,
                    volume_key: text(SourceText::VolumeKey)?,
                    file_path: text(SourceText::FilePath)?,
                    file_name: text(SourceText::FileName)?,
                    source_kind: text(SourceText::SourceKind)?,
                    md5: text(SourceText::Md5)?,
                    sha256: text(SourceText::Sha256)?,
                    file_size: view.source_size(id)?,
                })
            })
            .collect()
    }

    /// Every (pattern, pattern kind), by id.
    pub fn patterns(&self) -> Result<Vec<(String, String)>, ColumnError> {
        let view = self.view();
        (0..view.pattern_count())
            .map(|id| {
                let (pattern, kind) = view.pattern(id)?;
                Ok((pattern.to_owned(), kind.to_owned()))
            })
            .collect()
    }

    /// The hit of `row`.
    pub fn hit(&self, row: u32) -> Result<Hit, ColumnError> {
        let view = self.view();
        let mut reader = view.reader();
        let fields = reader.fields(row)?;
        Ok(Hit {
            seq: fields.seq,
            source: view.source_of(row)?,
            file_offset: fields.file_offset,
            match_len: fields.match_len,
            match_count: fields.match_count,
            encoding: fields.encoding.to_owned(),
            pattern: fields.pattern.to_owned(),
            pattern_kind: fields.pattern_kind.to_owned(),
            context: fields.context.to_owned(),
            preview: fields.preview.map(str::to_owned),
        })
    }

    /// Checks the checksums and every rule a reader relies on.
    pub fn verify(&self) -> Result<(), ColumnError> {
        self.file.verify_checksums()?;
        let view = self.view();
        let rows = self.rows as usize;
        let mut previous: Option<u64> = None;
        for row in 0..rows {
            let seq = view.seq.get(row).unwrap_or(0);
            if previous.is_some_and(|previous| previous >= seq) {
                return Err(ColumnError::corrupt(format!(
                    "hit row {row} is out of order"
                )));
            }
            previous = Some(seq);
        }
        let sources = view.source_size.len();
        for (column, what) in view
            .source_strings
            .iter()
            .zip(["node", "volume", "path", "name", "kind", "md5", "sha256"])
        {
            column.check(sources, what)?;
        }
        view.source.check_below(sources as u64, "hit source")?;
        view.encodings.check(view.encodings.len(), "encoding")?;
        view.encoding
            .check_below(view.encodings.len() as u64, "hit encoding")?;
        view.pattern_texts
            .check(view.pattern_texts.len(), "pattern")?;
        view.pattern_kinds
            .check(view.pattern_texts.len(), "pattern kind")?;
        view.pattern
            .check_below(view.pattern_texts.len() as u64, "hit pattern")?;
        view.context.check(rows, "hit context")?;
        view.preview.check(self.rows.into(), "hit preview")?;
        view.empty_previews
            .check_ascending(self.rows.into(), "empty previews")
    }
}
