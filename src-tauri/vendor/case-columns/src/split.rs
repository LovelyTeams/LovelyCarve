//! Text columns of the timeline, stored in compressed blocks
//! ([`crate::packed`]):
//!
//! - split strings: the text up to and including the last separator is a
//!   dictionary entry (a directory, an id prefix), the rest is stored per
//!   row;
//! - sparse strings: the rows that have a value, ascending, and their
//!   values.

use crate::columns::{uint_section, SparseBuilder, StrDictionary, StringsBuilder, Uints};
use crate::error::ColumnError;
use crate::file::{ColumnFile, Section};
use crate::packed::{pack, Packed, PackedIds, PackedReader, BLOCK_BYTES, SMALL_BLOCK_BYTES};

/// Section ids of a split string column.
#[derive(Clone, Copy)]
pub(crate) struct SplitIds {
    /// The prefix id of each row.
    pub prefix: u32,
    /// The distinct prefixes.
    pub prefixes: PackedIds,
    /// What follows the prefix in each row.
    pub suffixes: PackedIds,
}

/// Builds a split string column in arrival order; [`Self::into_sections`]
/// writes it in another order.
pub(crate) struct SplitBuilder {
    separator: u8,
    prefixes: StrDictionary,
    prefix_of: Vec<u32>,
    suffixes: StringsBuilder,
}

impl SplitBuilder {
    pub(crate) fn new(separator: u8) -> Self {
        Self {
            separator,
            prefixes: StrDictionary::default(),
            prefix_of: Vec::new(),
            suffixes: StringsBuilder::default(),
        }
    }

    pub(crate) fn push(&mut self, text: &str) -> Result<(), ColumnError> {
        // The separator is ASCII, so both parts stay UTF-8.
        let cut = text
            .as_bytes()
            .iter()
            .rposition(|&byte| byte == self.separator)
            .map_or(0, |at| at + 1);
        let (prefix, suffix) = text.split_at(cut);
        self.prefix_of.push(self.prefixes.id_of(prefix)?);
        self.suffixes.push(suffix.as_bytes());
        Ok(())
    }

    pub(crate) fn into_sections(
        self,
        ids: SplitIds,
        order: &[u32],
    ) -> Result<Vec<Section>, ColumnError> {
        let mut sections = vec![uint_section(
            ids.prefix,
            order
                .iter()
                .map(|&index| u64::from(self.prefix_of[index as usize])),
        )];
        let prefixes = self.prefixes.values();
        sections.extend(pack(
            prefixes.len(),
            SMALL_BLOCK_BYTES,
            |index| prefixes.get(index),
            ids.prefixes,
        )?);
        let suffixes = &self.suffixes;
        sections.extend(pack(
            order.len(),
            BLOCK_BYTES,
            |row| suffixes.get(order[row] as usize),
            ids.suffixes,
        )?);
        Ok(sections)
    }
}

/// A split string column read from a file.
#[derive(Clone, Copy)]
pub(crate) struct Split<'a> {
    pub prefix: Uints<'a>,
    pub prefixes: Packed<'a>,
    pub suffixes: Packed<'a>,
}

impl<'a> Split<'a> {
    pub(crate) fn of(file: &'a ColumnFile, ids: SplitIds) -> Self {
        Self {
            prefix: Uints::of(file.section(ids.prefix)),
            prefixes: Packed::of(file, ids.prefixes),
            suffixes: Packed::of(file, ids.suffixes),
        }
    }

    pub(crate) fn reader(self) -> SplitReader<'a> {
        SplitReader {
            prefix: self.prefix,
            prefixes: self.prefixes.random_reader(),
            suffixes: self.suffixes.reader(),
        }
    }

    /// Every row names a stored prefix, and every text decodes.
    pub(crate) fn check(&self, rows: usize, what: &str) -> Result<(), ColumnError> {
        if self.prefix.len() != rows {
            return Err(ColumnError::corrupt(format!(
                "{what}: prefix ids do not cover the rows"
            )));
        }
        let prefixes = self.prefixes.count()?;
        self.prefix.check_below(prefixes as u64, what)?;
        self.prefixes.check(prefixes, what)?;
        self.suffixes.check(rows, what)
    }
}

/// Reads strings of a split column.
pub(crate) struct SplitReader<'a> {
    prefix: Uints<'a>,
    prefixes: PackedReader<'a>,
    suffixes: PackedReader<'a>,
}

impl SplitReader<'_> {
    pub(crate) fn get(&mut self, row: usize, what: &str) -> Result<String, ColumnError> {
        let prefix = self
            .prefix
            .get(row)
            .and_then(|prefix| usize::try_from(prefix).ok())
            .ok_or_else(|| ColumnError::corrupt(format!("{what} {row} out of range")))?;
        let mut text = self.prefixes.text(prefix, what)?.to_owned();
        text.push_str(self.suffixes.text(row, what)?);
        Ok(text)
    }
}

/// Section ids of a sparse string column in compressed blocks.
#[derive(Clone, Copy)]
pub(crate) struct PackedSparseIds {
    /// The rows that have a value, ascending.
    pub rows: u32,
    pub values: PackedIds,
}

/// The sections of a sparse column `builder`, its values at the rows of
/// `rank` (arrival index → row).
pub(crate) fn sparse_sections(
    builder: &SparseBuilder,
    ids: PackedSparseIds,
    rank: &[u32],
) -> Result<Vec<Section>, ColumnError> {
    let placed = builder.placed(rank);
    let values = builder.values();
    let mut sections = vec![uint_section(
        ids.rows,
        placed.iter().map(|&(row, _)| u64::from(row)),
    )];
    sections.extend(pack(
        placed.len(),
        BLOCK_BYTES,
        |index| values.get(placed[index].1 as usize),
        ids.values,
    )?);
    Ok(sections)
}

/// A sparse string column read from a file.
#[derive(Clone, Copy)]
pub(crate) struct PackedSparse<'a> {
    rows: Uints<'a>,
    values: Packed<'a>,
}

impl<'a> PackedSparse<'a> {
    pub(crate) fn of(file: &'a ColumnFile, ids: PackedSparseIds) -> Self {
        Self {
            rows: Uints::of(file.section(ids.rows)),
            values: Packed::of(file, ids.values),
        }
    }

    pub(crate) fn reader(self) -> PackedSparseReader<'a> {
        PackedSparseReader {
            rows: self.rows,
            values: self.values.reader(),
        }
    }

    pub(crate) fn check(&self, rows: u64, what: &str) -> Result<(), ColumnError> {
        self.rows.check_ascending(rows, what)?;
        self.values.check(self.rows.len(), what)
    }
}

/// Reads strings of a sparse column.
pub(crate) struct PackedSparseReader<'a> {
    rows: Uints<'a>,
    values: PackedReader<'a>,
}

impl PackedSparseReader<'_> {
    pub(crate) fn get(&mut self, row: u32, what: &str) -> Result<&str, ColumnError> {
        let at = self.rows.lower_bound(u64::from(row));
        if self.rows.get(at) == Some(u64::from(row)) {
            self.values.text(at, what)
        } else {
            Ok("")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::ranks;
    use crate::file::{to_bytes, Kind};

    const KIND: Kind = Kind {
        magic: *b"LCSPLITT",
        version: 1,
        name: "split test",
    };

    fn ids(base: u32) -> PackedIds {
        PackedIds {
            first: base,
            ends: base + 1,
            sizes: base + 2,
            bytes: base + 3,
        }
    }

    #[test]
    fn split_and_sparse_strings_read_back_in_the_written_order() {
        let order = [2u32, 0, 1];
        let mut split = SplitBuilder::new(b'/');
        for text in ["/a/b.txt", "plain", "/a/c.txt"] {
            split.push(text).unwrap();
        }
        let mut sparse = SparseBuilder::default();
        sparse.push(1, "one");
        sparse.push(2, "");
        let split_ids = SplitIds {
            prefix: 1,
            prefixes: ids(2),
            suffixes: ids(6),
        };
        let sparse_ids = PackedSparseIds {
            rows: 10,
            values: ids(11),
        };
        let mut sections = split.into_sections(split_ids, &order).unwrap();
        sections.extend(sparse_sections(&sparse, sparse_ids, &ranks(&order)).unwrap());
        let file = ColumnFile::from_bytes(to_bytes(&KIND, 3, &sections).unwrap(), &KIND).unwrap();

        let split = Split::of(&file, split_ids);
        split.check(3, "split").unwrap();
        assert!(split.check(2, "split").is_err());
        assert_eq!(split.prefixes.count().unwrap(), 2);
        let mut reader = split.reader();
        let texts: Vec<String> = (0..3)
            .map(|row| reader.get(row, "split").unwrap())
            .collect();
        assert_eq!(texts, ["/a/c.txt", "/a/b.txt", "plain"]);
        assert!(reader.get(3, "split").is_err());

        let sparse = PackedSparse::of(&file, sparse_ids);
        sparse.check(3, "sparse").unwrap();
        let mut reader = sparse.reader();
        // Arrival 1 ("one") lands on row 2; the empty value is not stored.
        assert_eq!(reader.get(2, "sparse").unwrap(), "one");
        assert_eq!(reader.get(0, "sparse").unwrap(), "");
        assert_eq!(reader.get(1, "sparse").unwrap(), "");
    }
}
