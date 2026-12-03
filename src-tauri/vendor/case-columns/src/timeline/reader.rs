//! Reading a segment: opening it, its rows and its full check.

use std::cell::RefCell;
use std::path::Path;

use super::{section, KIND, MAX_ROWS};
use crate::columns::{Ints, Strings, Times, Uints};
use crate::error::ColumnError;
use crate::file::ColumnFile;
use crate::split::{PackedSparse, PackedSparseReader, Split, SplitReader};

/// An opened segment. Opening checks the header, the section table and the
/// lengths of the per-row columns; every value read later is bounds-checked,
/// so a damaged file gives errors, not panics. [`Segment::verify`] checks
/// everything else.
pub struct Segment {
    file: ColumnFile,
    rows: u32,
}

/// One event class of a segment and how many rows it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    pub from_app: String,
    pub data_type: i32,
    pub tl_flag: String,
    pub tid: String,
    pub rows: u64,
}

/// One event, as it was pushed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub time: i64,
    pub from_app: String,
    pub data_type: i32,
    pub tl_flag: String,
    pub tid: String,
    pub deleted: bool,
    pub oid: String,
    pub content: String,
    pub extra: String,
}

/// The columns of a segment, borrowed from its bytes.
#[derive(Clone, Copy)]
pub(crate) struct Columns<'a> {
    pub time: Times<'a>,
    pub class: Uints<'a>,
    pub class_apps: Strings<'a>,
    pub class_types: Ints<'a>,
    pub class_flags: Strings<'a>,
    pub class_tasks: Strings<'a>,
    pub class_rows: Uints<'a>,
    pub deleted: Uints<'a>,
    pub oid: Split<'a>,
    pub content: Split<'a>,
    pub extra: PackedSparse<'a>,
}

impl Segment {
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
            .ok_or_else(|| ColumnError::corrupt("more rows than a segment holds"))?;
        let segment = Self {
            file,
            rows: rows as u32,
        };
        let columns = segment.columns()?;
        let per_row = [
            ("time", columns.time.len()),
            ("class", columns.class.len()),
            ("oid", columns.oid.prefix.len()),
            ("content", columns.content.prefix.len()),
        ];
        if let Some((what, _)) = per_row.iter().find(|(_, len)| *len != rows) {
            return Err(ColumnError::corrupt(format!(
                "the {what} column does not cover the rows"
            )));
        }
        let classes = columns.class_apps.len();
        if [
            columns.class_types.len(),
            columns.class_flags.len(),
            columns.class_tasks.len(),
            columns.class_rows.len(),
        ]
        .iter()
        .any(|len| *len != classes)
        {
            return Err(ColumnError::corrupt("the class columns disagree"));
        }
        Ok(segment)
    }

    pub(crate) fn columns(&self) -> Result<Columns<'_>, ColumnError> {
        let file = &self.file;
        Ok(Columns {
            time: Times::of(
                file.section(section::TIME.0),
                file.section(section::TIME.1),
                "time",
            )?,
            class: Uints::of(file.section(section::CLASS)),
            class_apps: Strings::of(file, section::CLASS_APP_OFFSETS, section::CLASS_APP_BYTES),
            class_types: Ints::of(file.section(section::CLASS_TYPE), "class type")?,
            class_flags: Strings::of(file, section::CLASS_FLAG_OFFSETS, section::CLASS_FLAG_BYTES),
            class_tasks: Strings::of(file, section::CLASS_TASK_OFFSETS, section::CLASS_TASK_BYTES),
            class_rows: Uints::of(file.section(section::CLASS_ROWS)),
            deleted: Uints::of(file.section(section::DELETED)),
            oid: Split::of(file, section::OID),
            content: Split::of(file, section::CONTENT),
            extra: PackedSparse::of(file, section::EXTRA),
        })
    }

    pub fn row_count(&self) -> u32 {
        self.rows
    }

    /// Size of the file in bytes.
    pub fn file_len(&self) -> u64 {
        self.file.len()
    }

    /// The bytes the builder was given as the segment's description.
    pub fn meta(&self) -> &[u8] {
        self.file
            .section(section::META)
            .map_or(&[][..], |found| found.bytes)
    }

    /// Every class, by id.
    pub fn classes(&self) -> Result<Vec<Class>, ColumnError> {
        let columns = self.columns()?;
        (0..columns.class_apps.len())
            .map(|class| class_at(&columns, class))
            .collect()
    }

    /// The time of `row`.
    pub fn time(&self, row: u32) -> Result<i64, ColumnError> {
        self.columns()?
            .time
            .get(row as usize)
            .ok_or_else(|| ColumnError::corrupt(format!("row {row} out of range")))
    }

    /// The event of `row`.
    pub fn event(&self, row: u32) -> Result<Event, ColumnError> {
        self.view()?.event(row)
    }

    /// The columns of the segment, for reading many rows.
    pub fn view(&self) -> Result<SegmentView<'_>, ColumnError> {
        let columns = self.columns()?;
        Ok(SegmentView {
            columns,
            texts: RefCell::new(TextReaders {
                oid: columns.oid.reader(),
                content: columns.content.reader(),
                extra: columns.extra.reader(),
            }),
        })
    }

    /// Checks the checksums and every rule a reader relies on: times
    /// ascending, class ids and counts, deleted rows, split and sparse
    /// strings.
    pub fn verify(&self) -> Result<(), ColumnError> {
        self.file.verify_checksums()?;
        let columns = self.columns()?;
        let rows = self.rows as usize;
        let mut previous = i64::MIN;
        for row in 0..rows {
            let time = columns.time.get(row).unwrap_or(i64::MIN);
            if time < previous {
                return Err(ColumnError::corrupt(format!(
                    "row {row} is out of time order"
                )));
            }
            previous = time;
        }
        let classes = columns.class_apps.len();
        columns.class_apps.check(classes, "class source")?;
        columns.class_flags.check(classes, "class role")?;
        columns.class_tasks.check(classes, "class task")?;
        let mut counted = vec![0u64; classes];
        for row in 0..rows {
            let class = columns
                .class
                .get(row)
                .and_then(|class| usize::try_from(class).ok())
                .filter(|class| *class < classes)
                .ok_or_else(|| ColumnError::corrupt(format!("row {row} names no class")))?;
            counted[class] += 1;
        }
        for (class, count) in counted.iter().enumerate() {
            let stored = columns.class_rows.get(class).unwrap_or(u64::MAX);
            if i32::try_from(columns.class_types.get(class).unwrap_or(i64::MAX)).is_err()
                || stored != *count
            {
                return Err(ColumnError::corrupt(format!(
                    "class {class} does not match its rows"
                )));
            }
        }
        columns
            .deleted
            .check_ascending(self.rows.into(), "deleted rows")?;
        columns.oid.check(rows, "source key")?;
        columns.content.check(rows, "content")?;
        columns.extra.check(self.rows.into(), "detail")
    }
}

/// Readers of the text columns, each keeping the block it decoded last.
struct TextReaders<'a> {
    oid: SplitReader<'a>,
    content: SplitReader<'a>,
    extra: PackedSparseReader<'a>,
}

/// The columns of a segment, borrowed from its bytes. Building one locates
/// every section; a loop over the rows builds it once and reads from it, and
/// rows read in order decode each text block once.
pub struct SegmentView<'a> {
    columns: Columns<'a>,
    texts: RefCell<TextReaders<'a>>,
}

impl SegmentView<'_> {
    /// The event of `row`.
    pub fn event(&self, row: u32) -> Result<Event, ColumnError> {
        event_at(&self.columns, &mut self.texts.borrow_mut(), row)
    }

    /// The time of `row`.
    pub fn time(&self, row: u32) -> Result<i64, ColumnError> {
        self.columns
            .time
            .get(row as usize)
            .ok_or_else(|| ColumnError::corrupt(format!("row {row} out of range")))
    }
}

pub(crate) fn class_at(columns: &Columns<'_>, class: usize) -> Result<Class, ColumnError> {
    Ok(Class {
        from_app: columns.class_apps.get(class, "class source")?.to_owned(),
        data_type: class_type(columns, class)?,
        tl_flag: columns.class_flags.get(class, "class role")?.to_owned(),
        tid: columns.class_tasks.get(class, "class task")?.to_owned(),
        rows: columns.class_rows.get(class).unwrap_or(0),
    })
}

pub(crate) fn class_type(columns: &Columns<'_>, class: usize) -> Result<i32, ColumnError> {
    columns
        .class_types
        .get(class)
        .and_then(|value| i32::try_from(value).ok())
        .ok_or_else(|| ColumnError::corrupt(format!("class {class} has no data type")))
}

fn event_at(
    columns: &Columns<'_>,
    texts: &mut TextReaders<'_>,
    row: u32,
) -> Result<Event, ColumnError> {
    let index = row as usize;
    let missing = || ColumnError::corrupt(format!("row {row} out of range"));
    let time = columns.time.get(index).ok_or_else(missing)?;
    let class = columns
        .class
        .get(index)
        .and_then(|class| usize::try_from(class).ok())
        .ok_or_else(missing)?;
    Ok(Event {
        time,
        from_app: columns.class_apps.get(class, "class source")?.to_owned(),
        data_type: class_type(columns, class)?,
        tl_flag: columns.class_flags.get(class, "class role")?.to_owned(),
        tid: columns.class_tasks.get(class, "class task")?.to_owned(),
        deleted: columns.deleted.contains_sorted(u64::from(row)),
        oid: texts.oid.get(index, "source key")?,
        content: texts.content.get(index, "content")?,
        extra: texts.extra.get(row, "detail")?.to_owned(),
    })
}
