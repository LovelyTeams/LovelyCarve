//! Reading an index in place.
//!
//! Opening checks the header, the section table and the length of every
//! section, and nothing else: it does not scan the data. Lookups check the
//! offsets they follow, so a damaged file gives [`IndexError::Corrupt`]
//! instead of a panic. [`VolumeIndex::verify`] is the full check.

mod backing;
mod query;
mod resolve;
mod sections;
mod verify;

pub use query::{
    ExtensionRule, Filter, KindRule, KindSet, NameRule, PathRule, Scope, Sort, SortKey, TimeSource,
    TimeWindow,
};

use std::borrow::Cow;
use std::fs::File;
use std::ops::Range;
use std::path::Path;

use backing::Backing;
use sections::{strings, typed, Spans};

use crate::builder::BuiltIndex;
use crate::entry::{
    DirStats, Entry, EntryKind, IndexIdentity, IndexSummary, TimeField, Unreadable,
};
use crate::error::IndexError;
use crate::format::{
    flag, Header, SectionId, TableEntry, DIR_COMPLETE, HEADER_LEN, MAX_ROWS, ORPHAN_PARENT,
    PATH_ABSOLUTE, ROOT_PARENT, TABLE_ENTRY_LEN, TIME_NONE, TIME_UNPARSED,
};
use crate::meta::Meta;
use crate::strings::StrSection;
use crate::timestamp;

/// Where a row hangs in the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parent {
    /// A top-level row of the volume.
    Root,
    Row(u32),
    /// Listed under a parent id that names no directory of the index.
    Orphan,
}

/// The rows listed directly under one parent, in natural name order.
pub struct Children<'a> {
    ends: &'a [u32],
    next: u32,
    end: u32,
}

impl Iterator for Children<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.next >= self.end {
            return None;
        }
        let row = self.next;
        // The next sibling starts where this row's subtree ends. A damaged
        // column cannot stall the walk: it always moves forward.
        let after = self.ends.get(row as usize).copied().unwrap_or(self.end);
        self.next = after.max(row + 1);
        Some(row)
    }
}

/// One entry of an index's section table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionInfo {
    /// The section's number in the format.
    pub id: u32,
    /// What the section holds; empty for a section this build does not know.
    pub name: String,
    /// Bytes per element; 1 for raw bytes.
    pub element: u32,
    /// Where the section starts. Two sections with the same bytes share one
    /// range of the file.
    pub offset: u64,
    pub bytes: u64,
    pub checksum: u32,
}

/// An index opened for reading. Rows are numbered from 0 in pre-order.
pub struct VolumeIndex {
    backing: Backing,
    entries: Vec<TableEntry>,
    spans: Spans,
    rows: u32,
    meta: Meta,
}

impl VolumeIndex {
    /// Maps the file at `path` and checks its header and section table.
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        let file = File::open(path)?;
        if file.metadata()?.len() < HEADER_LEN as u64 {
            return Err(IndexError::Unsupported(
                "file is shorter than an index header".into(),
            ));
        }
        Self::from_backing(backing::map_file(&file)?)
    }

    /// Reads an index from memory, as [`BuiltIndex::to_bytes`] produces it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, IndexError> {
        Self::from_backing(Backing::owned(bytes))
    }

    fn from_backing(backing: Backing) -> Result<Self, IndexError> {
        let (entries, spans, rows, meta) = {
            let bytes = backing.bytes();
            let header = Header::decode(bytes)?;
            if header.file_len != bytes.len() as u64 {
                return Err(IndexError::corrupt("file length differs from the header"));
            }
            let rows = u32::try_from(header.rows)
                .ok()
                .filter(|&rows| rows as usize <= MAX_ROWS)
                .ok_or_else(|| IndexError::corrupt("row count out of range"))?;
            let table_bytes = usize::try_from(header.table_offset)
                .ok()
                .zip((header.section_count as usize).checked_mul(TABLE_ENTRY_LEN))
                .and_then(|(start, len)| bytes.get(start..start.checked_add(len)?))
                .ok_or_else(|| IndexError::corrupt("section table lies outside the file"))?;
            if crc32fast::hash(table_bytes) != header.table_crc {
                return Err(IndexError::corrupt("section table checksum mismatch"));
            }
            let entries: Vec<TableEntry> = table_bytes
                .as_chunks::<TABLE_ENTRY_LEN>()
                .0
                .iter()
                .filter_map(|entry| TableEntry::decode(entry))
                .collect();
            let spans = Spans::resolve(&entries, header.table_offset)?;
            let meta = Meta::decode(sections::raw(bytes, spans.meta).unwrap_or_default())?;
            (entries, spans, rows, meta)
        };
        let index = Self {
            backing,
            entries,
            spans,
            rows,
            meta,
        };
        index.check_shape()?;
        Ok(index)
    }

    /// Which volume the index covers and which walk produced it.
    pub fn identity(&self) -> &IndexIdentity {
        &self.meta.identity
    }

    pub fn summary(&self) -> &IndexSummary {
        &self.meta.summary
    }

    pub fn row_count(&self) -> u32 {
        self.rows
    }

    /// Size of the index in bytes.
    pub fn byte_len(&self) -> u64 {
        self.bytes().len() as u64
    }

    /// The section table, in file order: what the bytes of the index are
    /// spent on, and each section's checksum.
    pub fn sections(&self) -> Vec<SectionInfo> {
        self.entries
            .iter()
            .map(|entry| SectionInfo {
                id: entry.id,
                name: SectionId::name_of(entry.id).unwrap_or_default(),
                element: entry.element,
                offset: entry.offset,
                bytes: entry.len,
                checksum: entry.crc,
            })
            .collect()
    }

    // ----- rows ------------------------------------------------------------

    /// Every field of `row` as the walk handed it to the builder.
    pub fn entry(&self, row: u32) -> Result<Entry<'_>, IndexError> {
        let index = self.index_of(row)?;
        let flags = self.flags_of(row)?;
        let parent_id = match flags & flag::PARENT_ID_MASK {
            flag::PARENT_ID_NONE => None,
            flag::PARENT_ID_SAME => Some(self.query_parent_id(row)?),
            _ => Some(exception_text(
                self.u32s(self.spans.parent_id_rows),
                &self.strings(self.spans.parent_ids)?,
                row,
            )?),
        };
        let link_target = if flags & flag::HAS_LINK == 0 {
            None
        } else {
            Some(self.link_target(row)?)
        };
        let mut timestamps = [const { None }; 5];
        for (field, slot) in TimeField::ALL.into_iter().zip(&mut timestamps) {
            *slot = self.timestamp(row, field)?;
        }
        Ok(Entry {
            id: self.strings(self.spans.nids)?.str_of(index)?,
            name: self.strings(self.spans.names)?.str_of(index)?,
            parent_id,
            kind: EntryKind::from_bits(flags),
            size: self.u64_at(self.spans.size, index),
            deleted: flags & flag::DELETED != 0,
            inode: (flags & flag::HAS_INODE != 0).then(|| self.u64_at(self.spans.inode, index)),
            timestamps,
            link_target,
            has_snapshot: flags & flag::HAS_SNAPSHOT != 0,
            meta_addr: self.u64_at(self.spans.meta_addr, index),
            meta_addr_high: self.u64_at(self.spans.meta_addr_high, index),
        })
    }

    pub fn kind(&self, row: u32) -> Result<EntryKind, IndexError> {
        self.flags_of(row).map(EntryKind::from_bits)
    }

    pub fn is_deleted(&self, row: u32) -> Result<bool, IndexError> {
        Ok(self.flags_of(row)? & flag::DELETED != 0)
    }

    /// Whether `row` is a live directory the walk listed in full: its rows
    /// answer for it.
    pub fn is_walked(&self, row: u32) -> Result<bool, IndexError> {
        Ok(self.flags_of(row)? & flag::WALKED != 0)
    }

    pub fn name(&self, row: u32) -> Result<&str, IndexError> {
        self.strings(self.spans.names)?.str_of(self.index_of(row)?)
    }

    /// The node id of `row`.
    pub fn nid(&self, row: u32) -> Result<&str, IndexError> {
        self.strings(self.spans.nids)?.str_of(self.index_of(row)?)
    }

    /// One timestamp of `row`, spelled as the walk gave it.
    pub fn timestamp(
        &self,
        row: u32,
        field: TimeField,
    ) -> Result<Option<Cow<'_, str>>, IndexError> {
        let index = self.index_of(row)?;
        let column: &[i64] = typed(self.bytes(), self.spans.times[field.index()]);
        let Some(&value) = column.get(index) else {
            // A column no row has a value in is not stored.
            return Ok(None);
        };
        if value == TIME_NONE {
            return Ok(None);
        }
        if self.flags_of(row)? & flag::HAS_TIME_EXCEPTION != 0 {
            if let Some(text) = self.time_exception(row, field)? {
                return Ok(Some(Cow::Borrowed(text)));
            }
        }
        let rule = self.meta.time_rules[field.index()]
            .filter(|_| value != TIME_UNPARSED)
            .ok_or_else(|| IndexError::corrupt("timestamp without text or spelling rule"))?;
        let mut text = String::with_capacity(35);
        timestamp::format_into(value, rule.shape_for(value), &mut text);
        Ok(Some(Cow::Owned(text)))
    }

    /// The path of `row` within the volume, as the walk recorded it.
    pub fn path(&self, row: u32) -> Result<String, IndexError> {
        let names = self.strings(self.spans.names)?;
        let parents = self.u32s(self.spans.parent);
        let mut components: Vec<&str> = Vec::new();
        let mut base = "";
        let mut current = row;
        loop {
            let index = self.index_of(current)?;
            let stored = if self.flags_of(current)? & flag::HAS_PATH_EXCEPTION == 0 {
                None
            } else {
                Some(self.path_exception(current)?)
            };
            match stored {
                Some((PATH_ABSOLUTE, whole)) => {
                    base = whole;
                    break;
                }
                Some((_, tail)) => components.push(tail),
                None => components.push(names.str_of(index)?),
            }
            match parents.get(index).copied() {
                Some(above) if above < ORPHAN_PARENT => {
                    if above >= current {
                        return Err(IndexError::corrupt("a row's parent does not precede it"));
                    }
                    current = above;
                }
                _ => break,
            }
        }
        let len = base.len() + components.iter().map(|part| part.len() + 1).sum::<usize>();
        let mut path = String::with_capacity(len);
        path.push_str(base);
        for component in components.iter().rev() {
            path.push('/');
            path.push_str(component);
        }
        Ok(path)
    }

    // ----- tree ------------------------------------------------------------

    pub fn parent(&self, row: u32) -> Result<Parent, IndexError> {
        let index = self.index_of(row)?;
        match self.u32s(self.spans.parent).get(index).copied() {
            Some(ROOT_PARENT) => Ok(Parent::Root),
            Some(ORPHAN_PARENT) => Ok(Parent::Orphan),
            Some(above) if above < row => Ok(Parent::Row(above)),
            _ => Err(IndexError::corrupt("a row's parent does not precede it")),
        }
    }

    /// The id `row` was listed under: its parent directory's node id, the
    /// volume key for a top-level row, or the unresolved id of an orphan.
    pub fn query_parent_id(&self, row: u32) -> Result<&str, IndexError> {
        match self.parent(row)? {
            Parent::Root => Ok(&self.meta.identity.volume_key),
            Parent::Row(above) => self.nid(above),
            Parent::Orphan => {
                let starts = self.u32s(self.spans.orphan_starts);
                let group = starts
                    .partition_point(|&start| start <= row)
                    .checked_sub(1)
                    .ok_or_else(|| IndexError::corrupt("orphan row outside every group"))?;
                self.strings(self.spans.orphan_ids)?.str_of(group)
            }
        }
    }

    /// The rows listed directly under `parent` (`None` is the volume root),
    /// in natural name order.
    pub fn children(&self, parent: Option<u32>) -> Children<'_> {
        let ends = self.u32s(self.spans.subtree_end);
        let (next, end) = match parent {
            None => (0, self.meta.root_end),
            Some(row) => (
                row.saturating_add(1),
                ends.get(row as usize).copied().unwrap_or(0),
            ),
        };
        Children {
            ends,
            next,
            end: end.min(self.rows),
        }
    }

    /// Every row below `row`: its subtree without the row itself.
    pub fn subtree(&self, row: u32) -> Range<u32> {
        let start = row.saturating_add(1).min(self.rows);
        let end = self
            .u32s(self.spans.subtree_end)
            .get(row as usize)
            .copied()
            .unwrap_or(start);
        start..end.clamp(start, self.rows)
    }

    /// The live directories the walk could not read, in path order.
    pub fn unreadable(&self) -> Result<Vec<Unreadable<'_>>, IndexError> {
        let texts = self.strings(self.spans.unreadable)?;
        (0..texts.len() / 3)
            .map(|directory| {
                let at = directory * 3;
                Ok(Unreadable {
                    id: texts.str_of(at)?,
                    path: texts.str_of(at + 1)?,
                    error: texts.str_of(at + 2)?,
                })
            })
            .collect()
    }

    /// The rows of the volume root's own tree; orphan groups come after.
    pub fn rooted_rows(&self) -> Range<u32> {
        0..self.meta.root_end.min(self.rows)
    }

    /// The parent ids that name no directory of the index, each with the row
    /// range holding its rows and their subtrees.
    pub fn orphan_groups(&self) -> Result<Vec<(&str, Range<u32>)>, IndexError> {
        let starts = self.u32s(self.spans.orphan_starts);
        let ids = self.strings(self.spans.orphan_ids)?;
        starts
            .windows(2)
            .enumerate()
            .map(|(group, bounds)| Ok((ids.str_of(group)?, bounds[0]..bounds[1])))
            .collect()
    }

    /// The top-level rows of one orphan group, in natural name order.
    pub fn orphan_children(&self, rows: Range<u32>) -> Children<'_> {
        Children {
            ends: self.u32s(self.spans.subtree_end),
            next: rows.start,
            end: rows.end.min(self.rows),
        }
    }

    // ----- lookups ---------------------------------------------------------

    /// The row carrying node id `nid`. When several rows share an id (hard
    /// links, a directory listed twice) this is the first one the walk
    /// produced; for a directory, the row its children hang under.
    pub fn row_by_nid(&self, nid: &str) -> Result<Option<u32>, IndexError> {
        Ok(self.rows_by_nid(nid)?.first().copied())
    }

    /// Every row carrying node id `nid`, the one the walk produced first
    /// leading.
    pub fn rows_by_nid(&self, nid: &str) -> Result<&[u32], IndexError> {
        let order = self.u32s(self.spans.by_nid);
        let nids = self.strings(self.spans.nids)?;
        let key = nid.as_bytes();
        let start = first_not_before(order, |row| Ok(nids.bytes_of(row as usize)? < key))?;
        let rest = order.get(start..).unwrap_or_default();
        let len = leading_run(rest, |row| Ok(nids.bytes_of(row as usize)? == key))?;
        Ok(rest.get(..len).unwrap_or_default())
    }

    /// The child of `parent` (`None` is the volume root) whose lowercase name
    /// is `name_low`; the lowest row when several match.
    pub fn child_by_name(
        &self,
        parent: Option<u32>,
        name_low: &str,
    ) -> Result<Option<u32>, IndexError> {
        Ok(self.children_by_name(parent, name_low)?.first().copied())
    }

    /// Every child of `parent` (`None` is the volume root) whose lowercase
    /// name is `name_low`, in row order: names differing in case only, and a
    /// deleted entry beside the live one that replaced it.
    pub fn children_by_name(
        &self,
        parent: Option<u32>,
        name_low: &str,
    ) -> Result<&[u32], IndexError> {
        let order = self.u32s(self.spans.by_child);
        let parents = self.u32s(self.spans.parent);
        let names_low = self.strings(self.spans.names_low)?;
        let wanted = (parent.unwrap_or(ROOT_PARENT), name_low.as_bytes());
        let key_of = |row: u32| -> Result<(u32, &[u8]), IndexError> {
            let above = parents
                .get(row as usize)
                .copied()
                .ok_or_else(|| IndexError::corrupt("child order names a row outside the index"))?;
            Ok((above, names_low.bytes_of(row as usize)?))
        };
        let start = first_not_before(order, |row| Ok(key_of(row)? < wanted))?;
        let rest = order.get(start..).unwrap_or_default();
        let len = leading_run(rest, |row| Ok(key_of(row)? == wanted))?;
        Ok(rest.get(..len).unwrap_or_default())
    }

    /// The lowest row with this metadata address and sub-structure word.
    pub fn row_by_meta_addr(&self, address: u64, high: u64) -> Option<u32> {
        let order = self.u32s(self.spans.by_meta);
        let key = |row: u32| {
            (
                self.u64_at(self.spans.meta_addr, row as usize),
                self.u64_at(self.spans.meta_addr_high, row as usize),
            )
        };
        let at = order.partition_point(|&row| key(row) < (address, high));
        order
            .get(at)
            .copied()
            .filter(|&row| key(row) == (address, high))
    }

    /// The lowercase extension of `row`, `None` when it has none.
    pub fn extension(&self, row: u32) -> Result<Option<&str>, IndexError> {
        let index = self.index_of(row)?;
        match self.u32s(self.spans.ext_id).get(index).copied() {
            None | Some(0) => Ok(None),
            Some(id) => self
                .strings(self.spans.extensions)?
                .str_of(id as usize - 1)
                .map(Some),
        }
    }

    /// Lowercase extensions in byte order, each with its number of files.
    /// The first item, with an empty extension, counts files without one.
    pub fn extension_counts(&self) -> Result<Vec<(&str, u32)>, IndexError> {
        let counts = self.u32s(self.spans.ext_counts);
        let names = self.strings(self.spans.extensions)?;
        counts
            .iter()
            .enumerate()
            .map(|(id, &count)| {
                let name = match id.checked_sub(1) {
                    None => "",
                    Some(at) => names.str_of(at)?,
                };
                Ok((name, count))
            })
            .collect()
    }

    /// How many files with each lowercase extension `rows` hold, in byte
    /// order of the extension; the empty extension counts files without one.
    /// Only extensions with at least one file are listed. Directories,
    /// symlinks and unallocated rows are not counted.
    pub fn extension_counts_in(&self, rows: Range<u32>) -> Result<Vec<(&str, u64)>, IndexError> {
        let names = self.strings(self.spans.extensions)?;
        let flags: &[u16] = typed(self.bytes(), self.spans.flags);
        let ids = self.u32s(self.spans.ext_id);
        let mut counts = vec![0u64; names.len() + 1];
        let rows = rows.start as usize..(rows.end.min(self.rows)) as usize;
        let range = |column_len: usize| rows.start.min(column_len)..rows.end.min(column_len);
        for (&row_flags, &id) in flags
            .get(range(flags.len()))
            .unwrap_or_default()
            .iter()
            .zip(ids.get(range(ids.len())).unwrap_or_default())
        {
            if EntryKind::from_bits(row_flags) == EntryKind::File {
                if let Some(count) = counts.get_mut(id as usize) {
                    *count += 1;
                }
            }
        }
        counts
            .into_iter()
            .enumerate()
            .filter(|&(_, count)| count > 0)
            .map(|(id, count)| {
                let name = match id.checked_sub(1) {
                    None => "",
                    Some(at) => names.str_of(at)?,
                };
                Ok((name, count))
            })
            .collect()
    }

    /// The size of `row` in bytes.
    pub fn size(&self, row: u32) -> Result<u64, IndexError> {
        Ok(self.u64_at(self.spans.size, self.index_of(row)?))
    }

    /// Child counts of the directory at `row`; `None` when it is no directory.
    pub fn dir_stats(&self, row: u32) -> Option<DirStats> {
        let at = self.u32s(self.spans.dir_rows).binary_search(&row).ok()?;
        let flags: &[u8] = typed(self.bytes(), self.spans.dir_flags);
        Some(DirStats {
            children: *self.u32s(self.spans.dir_children).get(at)?,
            deleted_children: *self.u32s(self.spans.dir_deleted_children).get(at)?,
            live_files_below: *self.u32s(self.spans.dir_live_files).get(at)?,
            complete: flags.get(at)? & DIR_COMPLETE != 0,
        })
    }

    // ----- columns ---------------------------------------------------------

    fn bytes(&self) -> &[u8] {
        self.backing.bytes()
    }

    fn u32s(&self, span: sections::Span) -> &[u32] {
        typed(self.bytes(), span)
    }

    /// Element `index` of a 64-bit column; 0 when the column is not stored.
    fn u64_at(&self, span: sections::Span, index: usize) -> u64 {
        typed::<u64>(self.bytes(), span)
            .get(index)
            .copied()
            .unwrap_or(0)
    }

    fn strings(&self, span: sections::StrSpan) -> Result<StrSection<'_>, IndexError> {
        strings(self.bytes(), span)
    }

    fn index_of(&self, row: u32) -> Result<usize, IndexError> {
        if row < self.rows {
            Ok(row as usize)
        } else {
            Err(IndexError::corrupt(format!(
                "row {row} is outside the index ({} rows)",
                self.rows
            )))
        }
    }

    fn flags_of(&self, row: u32) -> Result<u16, IndexError> {
        let index = self.index_of(row)?;
        typed::<u16>(self.bytes(), self.spans.flags)
            .get(index)
            .copied()
            .ok_or_else(|| IndexError::corrupt("flags column is cut short"))
    }

    /// The text kept for one timestamp of `row` because its column does not
    /// spell it; `None` when the column does.
    fn time_exception(&self, row: u32, field: TimeField) -> Result<Option<&str>, IndexError> {
        let keys: &[u64] = typed(self.bytes(), self.spans.time_keys);
        let key = (u64::from(row) << 3) | field as u64;
        match keys.binary_search(&key) {
            Ok(at) => self.strings(self.spans.time_texts)?.str_of(at).map(Some),
            Err(_) => Ok(None),
        }
    }

    /// The link target of a row whose flags say it has one.
    fn link_target(&self, row: u32) -> Result<&str, IndexError> {
        exception_text(
            self.u32s(self.spans.link_rows),
            &self.strings(self.spans.links)?,
            row,
        )
    }

    /// The kind and text of the path exception of `row`.
    fn path_exception(&self, row: u32) -> Result<(u8, &str), IndexError> {
        let at = self
            .u32s(self.spans.path_rows)
            .binary_search(&row)
            .map_err(|_| IndexError::corrupt("row is missing from the path exceptions"))?;
        let kinds: &[u8] = typed(self.bytes(), self.spans.path_kinds);
        let kind = kinds
            .get(at)
            .copied()
            .ok_or_else(|| IndexError::corrupt("path exception kinds are cut short"))?;
        Ok((kind, self.strings(self.spans.paths)?.str_of(at)?))
    }
}

/// Binary search in a sorted row order: the first position whose row `before`
/// does not put ahead of the wanted key, or the length when it does so for
/// every row. `before` fails on a row the index cannot read.
fn first_not_before(
    order: &[u32],
    mut before: impl FnMut(u32) -> Result<bool, IndexError>,
) -> Result<usize, IndexError> {
    let (mut low, mut high) = (0usize, order.len());
    while low < high {
        let middle = low + (high - low) / 2;
        let row = order.get(middle).copied().unwrap_or_default();
        if before(row)? {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    Ok(low)
}

/// How many rows at the start of `order` are `same`, given that the ones
/// that are come first. A run is nearly always one row long, so it is probed
/// at doubling distances from its start: a short run costs a few
/// comparisons, a run of a million a few dozen.
fn leading_run(
    order: &[u32],
    mut same: impl FnMut(u32) -> Result<bool, IndexError>,
) -> Result<usize, IndexError> {
    let mut known = 0usize;
    let mut step = 1usize;
    // `order[..known]` is in the run; the next probe is `step` rows on.
    while let Some(&row) = order.get(known + step - 1) {
        if !same(row)? {
            break;
        }
        known += step;
        step *= 2;
    }
    let unknown = order
        .get(known..(known + step - 1).min(order.len()))
        .unwrap_or_default();
    Ok(known + first_not_before(unknown, same)?)
}

/// The text an exception table keeps for `row`: `rows` lists the rows that
/// have one, in order, and `texts` holds theirs at the same positions.
fn exception_text<'a>(
    rows: &[u32],
    texts: &StrSection<'a>,
    row: u32,
) -> Result<&'a str, IndexError> {
    let at = rows
        .binary_search(&row)
        .map_err(|_| IndexError::corrupt("row is missing from an exception table"))?;
    texts.str_of(at)
}

/// The order columns, read whole by the tests.
#[cfg(test)]
pub(crate) struct OrderColumns<'a> {
    pub name_rank: &'a [u32],
    pub path_rank: &'a [u32],
    pub nid_rank: &'a [u32],
    pub by_name: &'a [u32],
    pub by_meta: &'a [u32],
}

#[cfg(test)]
impl VolumeIndex {
    pub(crate) fn order_columns(&self) -> OrderColumns<'_> {
        OrderColumns {
            name_rank: self.u32s(self.spans.name_rank),
            path_rank: self.u32s(self.spans.path_rank),
            nid_rank: self.u32s(self.spans.nid_rank),
            by_name: self.u32s(self.spans.by_name),
            by_meta: self.u32s(self.spans.by_meta),
        }
    }
}

impl BuiltIndex {
    /// The index as a reader over heap memory: what serves queries when the
    /// file cannot be written.
    pub fn into_index(self) -> Result<VolumeIndex, IndexError> {
        VolumeIndex::from_bytes(&self.to_bytes()?)
    }
}
