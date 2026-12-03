//! Text columns in compressed blocks.
//!
//! The strings of a column, in row order, are cut into blocks of about a
//! given number of bytes and each block is compressed on its own (zstd).
//! Reading one string decodes its block; a page of neighbouring rows decodes
//! a few blocks, and a scan decodes every block it covers once, on several
//! threads. A block holds how many strings it has and the length of each
//! (LEB128), then their bytes.

use std::ops::Range;

use rayon::prelude::*;
use zstd::bulk::{Compressor, Decompressor};

use crate::columns::{uint_section, Uints};
use crate::error::ColumnError;
use crate::file::{ColumnFile, Section};

/// A block is written once and read often, and the level hardly changes the
/// size of these short repetitive texts.
const LEVEL: i32 = 3;
/// Bytes of text one block holds, unless one string alone is larger.
pub(crate) const BLOCK_BYTES: usize = 64 * 1024;
/// The block size of dictionaries, whose entries are read one by one in no
/// particular order.
pub(crate) const SMALL_BLOCK_BYTES: usize = 8 * 1024;
/// Blocks a reader of strings in no particular order keeps decoded.
const KEPT_BLOCKS: usize = 64;
/// Most bytes a block may unpack to.
const MAX_BLOCK_BYTES: usize = 64 << 20;

/// Section ids of a packed text column.
#[derive(Clone, Copy)]
pub(crate) struct PackedIds {
    /// The first string of each block.
    pub first: u32,
    /// The end of each block in `bytes`.
    pub ends: u32,
    /// What each block unpacks to, in bytes.
    pub sizes: u32,
    pub bytes: u32,
}

impl PackedIds {
    /// The four ids from `first` on.
    pub(crate) const fn from(first: u32) -> Self {
        Self {
            first,
            ends: first + 1,
            sizes: first + 2,
            bytes: first + 3,
        }
    }
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// The value at `at`, and the position after it.
fn read_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7F).checked_shl(shift)?;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

/// Lays `count` strings out in compressed blocks.
pub(crate) fn pack<'t>(
    count: usize,
    block_bytes: usize,
    text: impl Fn(usize) -> &'t [u8] + Sync,
    ids: PackedIds,
) -> Result<Vec<Section>, ColumnError> {
    let mut starts: Vec<usize> = Vec::new();
    let mut held = 0usize;
    for index in 0..count {
        let len = text(index).len();
        if len > MAX_BLOCK_BYTES / 2 {
            return Err(ColumnError::TooLarge("a text longer than a block may hold"));
        }
        if starts.is_empty() || held + len > block_bytes {
            starts.push(index);
            held = 0;
        }
        held += len;
    }
    let packed: Vec<(Vec<u8>, usize)> = starts
        .par_iter()
        .enumerate()
        .map_init(
            || None,
            |compressor: &mut Option<Compressor<'static>>, (block, &start)| {
                let end = starts.get(block + 1).copied().unwrap_or(count);
                let mut payload = Vec::with_capacity(block_bytes + 4 * (end - start));
                push_varint(&mut payload, (end - start) as u64);
                for index in start..end {
                    push_varint(&mut payload, text(index).len() as u64);
                }
                for index in start..end {
                    payload.extend_from_slice(text(index));
                }
                let compressor = match compressor {
                    Some(compressor) => compressor,
                    None => compressor.insert(Compressor::new(LEVEL)?),
                };
                Ok((compressor.compress(&payload)?, payload.len()))
            },
        )
        .collect::<Result<_, ColumnError>>()?;
    let mut bytes = Vec::with_capacity(packed.iter().map(|(block, _)| block.len()).sum());
    let mut ends = Vec::with_capacity(packed.len());
    for (block, _) in &packed {
        bytes.extend_from_slice(block);
        ends.push(bytes.len() as u64);
    }
    Ok(vec![
        uint_section(ids.first, starts.iter().map(|&start| start as u64)),
        uint_section(ids.ends, ends.iter().copied()),
        uint_section(ids.sizes, packed.iter().map(|(_, size)| *size as u64)),
        Section {
            id: ids.bytes,
            element: 1,
            bytes,
        },
    ])
}

/// A packed text column read from a file.
#[derive(Clone, Copy)]
pub(crate) struct Packed<'a> {
    first: Uints<'a>,
    ends: Uints<'a>,
    sizes: Uints<'a>,
    bytes: &'a [u8],
}

impl<'a> Packed<'a> {
    pub(crate) fn of(file: &'a ColumnFile, ids: PackedIds) -> Self {
        Self {
            first: Uints::of(file.section(ids.first)),
            ends: Uints::of(file.section(ids.ends)),
            sizes: Uints::of(file.section(ids.sizes)),
            bytes: file.section(ids.bytes).map_or(&[][..], |found| found.bytes),
        }
    }

    pub(crate) fn blocks(&self) -> usize {
        self.first.len()
    }

    /// How many strings the column holds: its last block says.
    pub(crate) fn count(&self) -> Result<usize, ColumnError> {
        let Some(last) = self.blocks().checked_sub(1) else {
            return Ok(0);
        };
        let mut reader = self.reader();
        let block = reader.load(last)?;
        Ok(block.first + block.ends.len())
    }

    /// The strings of block `block`, in a column of `count`.
    fn strings_of(&self, block: usize, count: usize) -> Option<Range<usize>> {
        let start = usize::try_from(self.first.get(block)?).ok()?;
        let end = match self.first.get(block + 1) {
            Some(end) => usize::try_from(end).ok()?,
            None => count,
        };
        (start <= end).then_some(start..end)
    }

    /// A reader of the column that keeps the block it decoded last, so
    /// reading neighbouring strings decodes each block once.
    pub(crate) fn reader(self) -> PackedReader<'a> {
        self.reader_keeping(1)
    }

    /// A reader that keeps several decoded blocks, for strings read in no
    /// particular order.
    pub(crate) fn random_reader(self) -> PackedReader<'a> {
        self.reader_keeping(KEPT_BLOCKS)
    }

    fn reader_keeping(self, blocks: usize) -> PackedReader<'a> {
        PackedReader {
            column: self,
            decoder: None,
            blocks: (0..blocks).map(|_| Block::default()).collect(),
            last: 0,
        }
    }

    /// The `what` strings of every block decode, number `count` together and
    /// are UTF-8.
    pub(crate) fn check(&self, count: usize, what: &str) -> Result<(), ColumnError> {
        let blocks = self.blocks();
        if self.ends.len() != blocks || self.sizes.len() != blocks || (count == 0) != (blocks == 0)
        {
            return Err(ColumnError::corrupt(format!("{what}: blocks disagree")));
        }
        if self.first.get(0).is_some_and(|first| first != 0) {
            return Err(ColumnError::corrupt(format!(
                "{what}: the first block does not start at the first string"
            )));
        }
        self.first.check_ascending(count as u64, what)?;
        if blocks > 0 && self.ends.get(blocks - 1) != Some(self.bytes.len() as u64) {
            return Err(ColumnError::corrupt(format!(
                "{what}: blocks do not cover the packed bytes"
            )));
        }
        (0..blocks)
            .into_par_iter()
            .map_init(
                || self.reader(),
                |reader, block| {
                    let held = reader.load(block)?.ends.len();
                    let strings = self.strings_of(block, count).ok_or_else(|| {
                        ColumnError::corrupt(format!("{what}: block {block} is empty"))
                    })?;
                    if held != strings.len() {
                        return Err(ColumnError::corrupt(format!(
                            "{what}: block {block} does not match its strings"
                        )));
                    }
                    for index in strings {
                        reader.text(index, what)?;
                    }
                    Ok(())
                },
            )
            .collect()
    }
}

/// A decoded block.
#[derive(Default)]
struct Block {
    /// Its number, if anything is decoded here.
    number: Option<usize>,
    /// The column index of its first string.
    first: usize,
    payload: Vec<u8>,
    /// Where the text of the strings starts in `payload`.
    text: usize,
    /// The end of each string, from `text`.
    ends: Vec<u32>,
}

impl Block {
    /// The bytes of string `index` of the column, if the block holds it.
    fn get(&self, index: usize) -> Option<&[u8]> {
        self.number?;
        let position = index.checked_sub(self.first)?;
        let end = *self.ends.get(position)? as usize;
        let start = match position.checked_sub(1) {
            Some(previous) => *self.ends.get(previous)? as usize,
            None => 0,
        };
        self.payload.get(self.text + start..self.text + end)
    }
}

/// Reads strings of a packed column.
pub(crate) struct PackedReader<'a> {
    column: Packed<'a>,
    decoder: Option<Decompressor<'static>>,
    /// Decoded blocks, each in the slot of its number modulo the slots.
    blocks: Vec<Block>,
    /// The slot read last.
    last: usize,
}

impl PackedReader<'_> {
    /// Decodes block `number`, unless it is held.
    fn load(&mut self, number: usize) -> Result<&Block, ColumnError> {
        let slot = number % self.blocks.len();
        self.last = slot;
        if self.blocks[slot].number != Some(number) {
            self.decode(number, slot)?;
        }
        Ok(&self.blocks[slot])
    }

    fn decode(&mut self, number: usize, slot: usize) -> Result<(), ColumnError> {
        let damaged = |reason: &str| ColumnError::corrupt(format!("text block {number}: {reason}"));
        let column = self.column;
        let first = column
            .first
            .get(number)
            .and_then(|first| usize::try_from(first).ok())
            .ok_or_else(|| damaged("out of range"))?;
        let start = match number.checked_sub(1) {
            Some(previous) => column.ends.get(previous),
            None => Some(0),
        };
        let packed = start
            .zip(column.ends.get(number))
            .and_then(|(start, end)| {
                column
                    .bytes
                    .get(usize::try_from(start).ok()?..usize::try_from(end).ok()?)
            })
            .ok_or_else(|| damaged("outside the packed bytes"))?;
        let size = column
            .sizes
            .get(number)
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| *size <= MAX_BLOCK_BYTES)
            .ok_or_else(|| damaged("unpacks to too much"))?;
        let decoder = match &mut self.decoder {
            Some(decoder) => decoder,
            None => self.decoder.insert(Decompressor::new()?),
        };
        let block = &mut self.blocks[slot];
        block.number = None;
        block.ends.clear();
        block.payload.clear();
        block.payload.reserve(size);
        decoder
            .decompress_to_buffer(packed, &mut block.payload)
            .map_err(|error| damaged(&error.to_string()))?;
        if block.payload.len() != size {
            return Err(damaged("unpacks to another size"));
        }
        let mut at = 0;
        let count = read_varint(&block.payload, &mut at)
            .and_then(|count| usize::try_from(count).ok())
            .filter(|count| *count <= size)
            .ok_or_else(|| damaged("has no strings"))?;
        let mut end = 0u32;
        for _ in 0..count {
            let len = read_varint(&block.payload, &mut at)
                .and_then(|len| u32::try_from(len).ok())
                .ok_or_else(|| damaged("has a damaged length"))?;
            end = end
                .checked_add(len)
                .ok_or_else(|| damaged("has a damaged length"))?;
            block.ends.push(end);
        }
        if at + end as usize != block.payload.len() {
            return Err(damaged("has a damaged length"));
        }
        block.text = at;
        block.first = first;
        block.number = Some(number);
        Ok(())
    }

    /// The bytes of string `index`; decodes its block when it is not held.
    pub(crate) fn bytes(&mut self, index: usize, what: &str) -> Result<&[u8], ColumnError> {
        let missing = || ColumnError::corrupt(format!("{what} {index} out of range"));
        if self.blocks[self.last].get(index).is_none() {
            let number = self
                .column
                .first
                .lower_bound(index as u64 + 1)
                .checked_sub(1)
                .ok_or_else(missing)?;
            self.load(number)?;
        }
        self.blocks[self.last].get(index).ok_or_else(missing)
    }

    /// String `index`.
    pub(crate) fn text(&mut self, index: usize, what: &str) -> Result<&str, ColumnError> {
        let bytes = self.bytes(index, what)?;
        std::str::from_utf8(bytes)
            .map_err(|_| ColumnError::corrupt(format!("{what} {index} is not UTF-8")))
    }
}
/// Rows one task scans; a smaller scan runs on the calling thread. Tests use
/// few rows, so that they run on several threads too.
const ROWS_PER_TASK: usize = if cfg!(test) { 64 } else { 32 * 1024 };

/// Scans `rows` in ranges, on several threads when there are enough of them,
/// each with its own `state`, and returns the results in row order.
pub(crate) fn scan_rows<S, T: Send, E: Send>(
    rows: Range<usize>,
    state: impl Fn() -> S + Sync + Send,
    scan: impl Fn(&mut S, Range<usize>) -> Result<T, E> + Sync + Send,
) -> Result<Vec<T>, E> {
    let tasks = rows.len().div_ceil(ROWS_PER_TASK);
    let range = |task: usize| {
        let start = rows.start + task * ROWS_PER_TASK;
        start..(start + ROWS_PER_TASK).min(rows.end)
    };
    if tasks <= 1 {
        return Ok(match tasks {
            0 => Vec::new(),
            _ => vec![scan(&mut state(), range(0))?],
        });
    }
    (0..tasks)
        .into_par_iter()
        .map_init(state, |state, task| scan(state, range(task)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::{to_bytes, Kind};

    const KIND: Kind = Kind {
        magic: *b"LCPACKED",
        version: 1,
        name: "packed test",
    };
    const IDS: PackedIds = PackedIds {
        first: 1,
        ends: 2,
        sizes: 3,
        bytes: 4,
    };

    fn file(texts: &[String]) -> ColumnFile {
        let sections = pack(texts.len(), 200, |index| texts[index].as_bytes(), IDS).unwrap();
        ColumnFile::from_bytes(
            to_bytes(&KIND, texts.len() as u64, &sections).unwrap(),
            &KIND,
        )
        .unwrap()
    }

    fn texts(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| match index % 5 {
                0 => String::new(),
                1 => "ä".repeat(index % 40),
                // Larger than a block.
                2 if index == 12 => "long ".repeat(100),
                _ => format!("text {index}"),
            })
            .collect()
    }

    #[test]
    fn strings_read_back_in_any_order() {
        for count in [0, 1, 7, 300] {
            let texts = texts(count);
            let file = file(&texts);
            let column = Packed::of(&file, IDS);
            column.check(count, "text").unwrap();
            let mut reader = column.reader();
            for index in (0..count)
                .rev()
                .chain(0..count)
                .chain([0, count / 2].into_iter().filter(|_| count > 0))
            {
                assert_eq!(reader.text(index, "text").unwrap(), texts[index]);
            }
            assert!(reader.text(count, "text").is_err());
            if count == 300 {
                assert!(column.blocks() > 3, "several blocks");
            }
        }
    }

    #[test]
    fn wrong_counts_and_damage_are_noticed() {
        let texts = texts(300);
        let file = file(&texts);
        let column = Packed::of(&file, IDS);
        assert!(column.check(299, "text").is_err());
        assert!(column.check(301, "text").is_err());
        assert!(column.check(0, "text").is_err());
        // A block cut short, or claiming another size, gives an error.
        let packed = Packed {
            bytes: &column.bytes[..column.bytes.len() - 4],
            ..column
        };
        assert!(packed.check(300, "text").is_err());
        let last = column.blocks() - 1;
        assert!(packed.reader().load(last).is_err());
    }

    #[test]
    fn ranges_cover_the_rows_in_order() {
        for rows in [0, 10, ROWS_PER_TASK, 3 * ROWS_PER_TASK + 5] {
            let pieces =
                scan_rows(7..7 + rows, || 0u32, |_, range| Ok::<_, ColumnError>(range)).unwrap();
            let joined: Vec<usize> = pieces.into_iter().flatten().collect();
            assert_eq!(joined, (7..7 + rows).collect::<Vec<_>>());
        }
        let failed = scan_rows(
            0..5 * ROWS_PER_TASK,
            || (),
            |(), range| {
                if range.start == 0 {
                    Err(ColumnError::Cancelled)
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(failed, Err(ColumnError::Cancelled)));
    }
}
