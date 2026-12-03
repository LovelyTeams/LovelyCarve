//! Column encodings shared by the file kinds:
//!
//! - unsigned integers stored in the narrowest of 1, 2, 4 or 8 bytes that
//!   holds the largest value (the section's element size says which);
//! - signed 64-bit integers;
//! - strings: an offsets section, one entry more than there are strings,
//!   and a bytes section;
//! - dictionaries: each distinct value stored once, rows store its id;
//! - split strings: the text up to and including the last separator is a
//!   dictionary entry (a directory, an id prefix), the rest is stored per
//!   row;
//! - sparse strings: the rows that have a value, ascending, and their
//!   values.

use std::collections::HashMap;

use crate::error::ColumnError;
use crate::file::{ColumnFile, Found, Section};

/// The narrowest element width (1, 2, 4 or 8 bytes) that holds `max`.
pub(crate) fn width_for(max: u64) -> u32 {
    if u8::try_from(max).is_ok() {
        1
    } else if u16::try_from(max).is_ok() {
        2
    } else if u32::try_from(max).is_ok() {
        4
    } else {
        8
    }
}

/// `values` as little-endian unsigned integers in the narrowest width.
pub(crate) fn uint_section(id: u32, values: impl ExactSizeIterator<Item = u64> + Clone) -> Section {
    let width = width_for(values.clone().max().unwrap_or(0));
    let mut bytes = Vec::with_capacity(values.len() * width as usize);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes()[..width as usize]);
    }
    Section {
        id,
        element: width,
        bytes,
    }
}

/// `values` as little-endian signed 64-bit integers.
pub(crate) fn i64_section(id: u32, values: impl ExactSizeIterator<Item = i64>) -> Section {
    let mut bytes = Vec::with_capacity(values.len() * 8);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    Section {
        id,
        element: 8,
        bytes,
    }
}

/// Unsigned integers read from a section. A missing section reads as an
/// empty column.
#[derive(Clone, Copy)]
pub(crate) struct Uints<'a> {
    bytes: &'a [u8],
    width: usize,
}

impl<'a> Uints<'a> {
    pub(crate) fn of(found: Option<Found<'a>>) -> Self {
        match found {
            Some(found) => Self {
                bytes: found.bytes,
                width: found.element as usize,
            },
            None => Self {
                bytes: &[],
                width: 1,
            },
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes.len() / self.width
    }

    pub(crate) fn get(&self, index: usize) -> Option<u64> {
        let start = index.checked_mul(self.width)?;
        let raw = self.bytes.get(start..start + self.width)?;
        let mut word = [0u8; 8];
        word[..self.width].copy_from_slice(raw);
        Some(u64::from_le_bytes(word))
    }

    /// The value at `index` as a row or id below 2^32.
    pub(crate) fn get_u32(&self, index: usize) -> Option<u32> {
        self.get(index).and_then(|value| u32::try_from(value).ok())
    }

    /// The first index whose value is not below `value`, in a column sorted
    /// ascending.
    pub(crate) fn lower_bound(&self, value: u64) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if self.get(middle).is_some_and(|found| found < value) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    /// Whether the column holds `value`, in a column sorted ascending.
    pub(crate) fn contains_sorted(&self, value: u64) -> bool {
        self.get(self.lower_bound(value)) == Some(value)
    }

    /// Checks that the values ascend strictly and stay below `limit`.
    pub(crate) fn check_ascending(&self, limit: u64, what: &str) -> Result<(), ColumnError> {
        let mut previous: Option<u64> = None;
        for index in 0..self.len() {
            let value = self.get(index).unwrap_or(u64::MAX);
            if value >= limit || previous.is_some_and(|previous| previous >= value) {
                return Err(ColumnError::corrupt(format!(
                    "{what} out of order or range"
                )));
            }
            previous = Some(value);
        }
        Ok(())
    }

    /// Checks that every value is below `limit`.
    pub(crate) fn check_below(&self, limit: u64, what: &str) -> Result<(), ColumnError> {
        if (0..self.len()).any(|index| self.get(index).is_none_or(|value| value >= limit)) {
            return Err(ColumnError::corrupt(format!("{what} out of range")));
        }
        Ok(())
    }
}

/// Signed 64-bit integers read from a section.
#[derive(Clone, Copy)]
pub(crate) struct Ints<'a> {
    bytes: &'a [u8],
}

impl<'a> Ints<'a> {
    pub(crate) fn of(found: Option<Found<'a>>, what: &str) -> Result<Self, ColumnError> {
        match found {
            Some(found) if found.element != 8 => Err(ColumnError::corrupt(format!(
                "{what} has {}-byte elements",
                found.element
            ))),
            Some(found) => Ok(Self { bytes: found.bytes }),
            None => Ok(Self { bytes: &[] }),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes.len() / 8
    }

    pub(crate) fn get(&self, index: usize) -> Option<i64> {
        let start = index.checked_mul(8)?;
        let raw = self.bytes.get(start..start + 8)?;
        Some(i64::from_le_bytes(raw.try_into().ok()?))
    }

    /// The first index in `low..high` whose value fails `before`, for a
    /// column on which `before` holds for a prefix.
    pub(crate) fn partition_point(
        &self,
        mut low: usize,
        mut high: usize,
        before: impl Fn(i64) -> bool,
    ) -> usize {
        while low < high {
            let middle = low + (high - low) / 2;
            if self.get(middle).is_some_and(&before) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}

/// A string column: offsets (one entry more than strings) and bytes.
#[derive(Clone, Copy)]
pub(crate) struct Strings<'a> {
    offsets: Uints<'a>,
    bytes: &'a [u8],
}

impl<'a> Strings<'a> {
    pub(crate) fn of(file: &'a ColumnFile, offsets: u32, bytes: u32) -> Self {
        Self {
            offsets: Uints::of(file.section(offsets)),
            bytes: file.section(bytes).map_or(&[][..], |found| found.bytes),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub(crate) fn bytes_of(&self, index: usize) -> Option<&'a [u8]> {
        let start = usize::try_from(self.offsets.get(index)?).ok()?;
        let end = usize::try_from(self.offsets.get(index + 1)?).ok()?;
        self.bytes.get(start..end)
    }

    pub(crate) fn get(&self, index: usize, what: &str) -> Result<&'a str, ColumnError> {
        let bytes = self
            .bytes_of(index)
            .ok_or_else(|| ColumnError::corrupt(format!("{what} {index} out of range")))?;
        std::str::from_utf8(bytes)
            .map_err(|_| ColumnError::corrupt(format!("{what} {index} is not UTF-8")))
    }

    /// Checks that the column holds `count` strings, that its offsets ascend
    /// from 0 to the end of the bytes and that every string is UTF-8.
    pub(crate) fn check(&self, count: usize, what: &str) -> Result<(), ColumnError> {
        if self.len() != count || (count == 0 && !self.bytes.is_empty()) {
            return Err(ColumnError::corrupt(format!(
                "{what}: {} strings, expected {count}",
                self.len()
            )));
        }
        if count == 0 {
            return Ok(());
        }
        let last = self.offsets.get(count).unwrap_or(u64::MAX);
        if self.offsets.get(0) != Some(0) || last != self.bytes.len() as u64 {
            return Err(ColumnError::corrupt(format!(
                "{what}: offsets do not cover the bytes"
            )));
        }
        for index in 0..count {
            let (start, end) = (self.offsets.get(index), self.offsets.get(index + 1));
            if start > end {
                return Err(ColumnError::corrupt(format!("{what}: offsets descend")));
            }
            self.get(index, what)?;
        }
        Ok(())
    }
}

/// Builds a string column.
#[derive(Default)]
pub(crate) struct StringsBuilder {
    offsets: Vec<u64>,
    bytes: Vec<u8>,
}

impl StringsBuilder {
    pub(crate) fn push(&mut self, text: &[u8]) {
        if self.offsets.is_empty() {
            self.offsets.push(0);
        }
        self.bytes.extend_from_slice(text);
        self.offsets.push(self.bytes.len() as u64);
    }

    pub(crate) fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub(crate) fn get(&self, index: usize) -> &[u8] {
        let start = self.offsets.get(index).copied().unwrap_or(0) as usize;
        let end = self.offsets.get(index + 1).copied().unwrap_or(0) as usize;
        self.bytes.get(start..end).unwrap_or_default()
    }

    /// The strings in the order of `order` (indexes into this column).
    pub(crate) fn permuted(&self, order: &[u32]) -> Self {
        let total: usize = order
            .iter()
            .map(|&index| self.get(index as usize).len())
            .sum();
        let mut sorted = Self {
            offsets: Vec::with_capacity(order.len() + 1),
            bytes: Vec::with_capacity(total),
        };
        for &index in order {
            sorted.push(self.get(index as usize));
        }
        sorted
    }

    pub(crate) fn into_sections(self, offsets: u32, bytes: u32) -> [Section; 2] {
        let offsets_section = uint_section(offsets, self.offsets.iter().copied());
        [
            offsets_section,
            Section {
                id: bytes,
                element: 1,
                bytes: self.bytes,
            },
        ]
    }
}

/// Distinct strings in first-seen order.
#[derive(Default)]
pub(crate) struct StrDictionary {
    ids: HashMap<Box<str>, u32>,
    values: StringsBuilder,
}

impl StrDictionary {
    pub(crate) fn id_of(&mut self, text: &str) -> Result<u32, ColumnError> {
        if let Some(&id) = self.ids.get(text) {
            return Ok(id);
        }
        let id = u32::try_from(self.values.len())
            .map_err(|_| ColumnError::TooLarge("more than 2^32 distinct strings"))?;
        self.ids.insert(text.into(), id);
        self.values.push(text.as_bytes());
        Ok(id)
    }

    pub(crate) fn into_sections(self, offsets: u32, bytes: u32) -> [Section; 2] {
        self.values.into_sections(offsets, bytes)
    }
}

/// Section ids of a split string column.
#[derive(Clone, Copy)]
pub(crate) struct SplitIds {
    pub prefix: u32,
    pub prefix_offsets: u32,
    pub prefix_bytes: u32,
    pub suffix_offsets: u32,
    pub suffix_bytes: u32,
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

    pub(crate) fn into_sections(self, ids: SplitIds, order: &[u32]) -> Vec<Section> {
        let prefix = uint_section(
            ids.prefix,
            order
                .iter()
                .map(|&index| u64::from(self.prefix_of[index as usize])),
        );
        let mut sections = vec![prefix];
        sections.extend(
            self.prefixes
                .into_sections(ids.prefix_offsets, ids.prefix_bytes),
        );
        sections.extend(
            self.suffixes
                .permuted(order)
                .into_sections(ids.suffix_offsets, ids.suffix_bytes),
        );
        sections
    }
}

/// A split string column read from a file.
#[derive(Clone, Copy)]
pub(crate) struct Split<'a> {
    pub prefix: Uints<'a>,
    pub prefixes: Strings<'a>,
    pub suffixes: Strings<'a>,
}

impl<'a> Split<'a> {
    pub(crate) fn of(file: &'a ColumnFile, ids: SplitIds) -> Self {
        Self {
            prefix: Uints::of(file.section(ids.prefix)),
            prefixes: Strings::of(file, ids.prefix_offsets, ids.prefix_bytes),
            suffixes: Strings::of(file, ids.suffix_offsets, ids.suffix_bytes),
        }
    }

    /// The prefix id and the suffix bytes of `row`.
    pub(crate) fn parts(&self, row: usize) -> Option<(usize, &'a [u8])> {
        let prefix = usize::try_from(self.prefix.get(row)?).ok()?;
        Some((prefix, self.suffixes.bytes_of(row)?))
    }

    pub(crate) fn get(&self, row: usize, what: &str) -> Result<String, ColumnError> {
        let (prefix, _) = self
            .parts(row)
            .ok_or_else(|| ColumnError::corrupt(format!("{what} {row} out of range")))?;
        let mut text = self.prefixes.get(prefix, what)?.to_owned();
        text.push_str(self.suffixes.get(row, what)?);
        Ok(text)
    }

    pub(crate) fn check(&self, rows: usize, what: &str) -> Result<(), ColumnError> {
        self.prefixes.check(self.prefixes.len(), what)?;
        if self.prefix.len() != rows {
            return Err(ColumnError::corrupt(format!(
                "{what}: prefix ids do not cover the rows"
            )));
        }
        self.prefix.check_below(self.prefixes.len() as u64, what)?;
        self.suffixes.check(rows, what)
    }
}

/// Section ids of a sparse string column.
#[derive(Clone, Copy)]
pub(crate) struct SparseIds {
    pub rows: u32,
    pub offsets: u32,
    pub bytes: u32,
}

/// Builds a sparse string column in arrival order.
#[derive(Default)]
pub(crate) struct SparseBuilder {
    /// Arrival index of each value.
    arrivals: Vec<u32>,
    values: StringsBuilder,
}

impl SparseBuilder {
    pub(crate) fn push(&mut self, arrival: u32, text: &str) {
        if !text.is_empty() {
            self.arrivals.push(arrival);
            self.values.push(text.as_bytes());
        }
    }

    /// Writes the values for the rows of `rank` (arrival index → row).
    pub(crate) fn into_sections(self, ids: SparseIds, rank: &[u32]) -> Vec<Section> {
        let mut placed: Vec<(u32, u32)> = self
            .arrivals
            .iter()
            .enumerate()
            .map(|(value, &arrival)| (rank[arrival as usize], value as u32))
            .collect();
        placed.sort_unstable();
        let order: Vec<u32> = placed.iter().map(|&(_, value)| value).collect();
        let mut sections = vec![uint_section(
            ids.rows,
            placed.iter().map(|&(row, _)| u64::from(row)),
        )];
        sections.extend(
            self.values
                .permuted(&order)
                .into_sections(ids.offsets, ids.bytes),
        );
        sections
    }
}

/// A sparse string column read from a file.
#[derive(Clone, Copy)]
pub(crate) struct Sparse<'a> {
    rows: Uints<'a>,
    values: Strings<'a>,
}

impl<'a> Sparse<'a> {
    pub(crate) fn of(file: &'a ColumnFile, ids: SparseIds) -> Self {
        Self {
            rows: Uints::of(file.section(ids.rows)),
            values: Strings::of(file, ids.offsets, ids.bytes),
        }
    }

    pub(crate) fn get(&self, row: u32, what: &str) -> Result<&'a str, ColumnError> {
        let at = self.rows.lower_bound(u64::from(row));
        if self.rows.get(at) == Some(u64::from(row)) {
            self.values.get(at, what)
        } else {
            Ok("")
        }
    }

    pub(crate) fn check(&self, rows: u64, what: &str) -> Result<(), ColumnError> {
        self.rows.check_ascending(rows, what)?;
        self.values.check(self.rows.len(), what)?;
        if (0..self.values.len())
            .any(|index| self.values.bytes_of(index).is_none_or(<[u8]>::is_empty))
        {
            return Err(ColumnError::corrupt(format!(
                "{what}: an empty value is stored"
            )));
        }
        Ok(())
    }
}

/// The rank of every arrival index in `order` (row → arrival index).
pub(crate) fn ranks(order: &[u32]) -> Vec<u32> {
    let mut rank = vec![0u32; order.len()];
    for (row, &arrival) in order.iter().enumerate() {
        rank[arrival as usize] = row as u32;
    }
    rank
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::{to_bytes, Kind};

    const KIND: Kind = Kind {
        magic: *b"LCCOLTST",
        version: 1,
        name: "column test",
    };

    #[test]
    fn widths_follow_the_largest_value() {
        assert_eq!(width_for(0), 1);
        assert_eq!(width_for(255), 1);
        assert_eq!(width_for(256), 2);
        assert_eq!(width_for(70_000), 4);
        assert_eq!(width_for(u64::from(u32::MAX) + 1), 8);
    }

    #[test]
    fn columns_read_back_what_was_built() {
        let order = [2u32, 0, 1];
        let mut split = SplitBuilder::new(b'/');
        for text in ["/a/b.txt", "plain", "/a/c.txt"] {
            split.push(text).unwrap();
        }
        let mut sparse = SparseBuilder::default();
        sparse.push(1, "one");
        sparse.push(2, "");
        let mut sections = vec![
            uint_section(1, [7u64, 300, 2].into_iter()),
            i64_section(2, [-5i64, 0, 9].into_iter()),
        ];
        let ids = SplitIds {
            prefix: 3,
            prefix_offsets: 4,
            prefix_bytes: 5,
            suffix_offsets: 6,
            suffix_bytes: 7,
        };
        sections.extend(split.into_sections(ids, &order));
        let sparse_ids = SparseIds {
            rows: 8,
            offsets: 9,
            bytes: 10,
        };
        sections.extend(sparse.into_sections(sparse_ids, &ranks(&order)));
        let file = ColumnFile::from_bytes(to_bytes(&KIND, 3, &sections).unwrap(), &KIND).unwrap();

        let uints = Uints::of(file.section(1));
        assert_eq!(
            (uints.len(), uints.get(1), uints.get(3)),
            (3, Some(300), None)
        );
        let ints = Ints::of(file.section(2), "ints").unwrap();
        assert_eq!(ints.get(0), Some(-5));
        assert_eq!(ints.partition_point(0, 3, |value| value < 1), 2);
        let split = Split::of(&file, ids);
        split.check(3, "split").unwrap();
        let texts: Vec<String> = (0..3).map(|row| split.get(row, "split").unwrap()).collect();
        assert_eq!(texts, ["/a/c.txt", "/a/b.txt", "plain"]);
        let sparse = Sparse::of(&file, sparse_ids);
        sparse.check(3, "sparse").unwrap();
        // Arrival 1 ("one") lands on row 2; the empty value is not stored.
        assert_eq!(sparse.get(2, "sparse").unwrap(), "one");
        assert_eq!(sparse.get(0, "sparse").unwrap(), "");
        assert_eq!(sparse.get(1, "sparse").unwrap(), "");
    }
}
